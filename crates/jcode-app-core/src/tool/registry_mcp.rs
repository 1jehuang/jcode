//! Register session MCP tools while retaining unchanged server connections.
use super::mcp_registration::notify_client;
use super::*;

pub(super) struct RegisteredMcpManager {
    session_id: Option<String>,
    working_dir: Option<std::path::PathBuf>,
    pooled: bool,
    manager: Arc<RwLock<crate::mcp::McpManager>>,
}

impl Registry {
    /// Like [`Self::register_mcp_tools`], but resolves project-local MCP config
    /// (`.mcp.json`, `.jcode/mcp.json`, `.claude/mcp.json`) against
    /// `working_dir` instead of the server process cwd. Remote/client sessions
    /// must pass their session working directory here (issue #420).
    pub async fn register_mcp_tools_for_dir(
        &self,
        event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::protocol::ServerEvent>>,
        shared_pool: Option<Arc<crate::mcp::SharedMcpPool>>,
        session_id: Option<String>,
        working_dir: Option<std::path::PathBuf>,
    ) {
        self.prepare_mcp_tools_for_dir(event_tx, shared_pool, session_id, working_dir)
            .await
            .await;
    }

    /// Prepare tool ownership without waiting on the manager or network.
    pub(crate) async fn prepare_mcp_tools_for_dir(
        &self,
        event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::protocol::ServerEvent>>,
        shared_pool: Option<std::sync::Arc<crate::mcp::SharedMcpPool>>,
        session_id: Option<String>,
        working_dir: Option<std::path::PathBuf>,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        use crate::mcp::McpManager;
        use std::sync::Arc;
        use tokio::sync::RwLock;

        let session_key = session_id.clone();
        let pooled = shared_pool.is_some();
        let context_dir = if pooled {
            working_dir.clone()
        } else {
            match std::env::current_dir() {
                Ok(dir) => Some(dir),
                Err(_) => {
                    crate::logging::warn(
                        "MCP registration could not resolve the working directory",
                    );
                    None
                }
            }
        };
        let session_servers =
            crate::session_env::session_mcp_servers(session_id.as_deref().unwrap_or(""));
        let fresh = if let Some(pool) = shared_pool {
            let sid = session_id.unwrap_or_else(|| "unknown".to_string());
            McpManager::with_shared_pool_for_dir(pool, sid, working_dir)
        } else {
            McpManager::new()
        };
        let fresh = fresh.with_session_servers(session_servers);
        let mut current = self.mcp_manager.lock().await;
        let reuse = current.as_ref().filter(|previous| {
            previous.session_id == session_key
                && previous.working_dir == context_dir
                && previous.pooled == pooled
        });
        let (mcp_manager, fresh) = if let Some(previous) = reuse {
            (Arc::clone(&previous.manager), Some(fresh))
        } else {
            (Arc::new(RwLock::new(fresh)), None)
        };
        *current = Some(RegisteredMcpManager {
            session_id: session_key.clone(),
            working_dir: context_dir,
            pooled,
            manager: Arc::clone(&mcp_manager),
        });

        // Register MCP management tool immediately (with registry for dynamic tool registration)
        let mcp_tool: Arc<dyn Tool> = Arc::new(
            mcp::McpManagementTool::new(Arc::clone(&mcp_manager)).with_registry(self.clone()),
        );
        self.register("mcp".to_string(), Arc::clone(&mcp_tool))
            .await;
        self.reconcile_mcp_tools(Vec::new()).await;
        self.register(
            "mcp_search".to_string(),
            Arc::new(mcp::McpSearchTool::new(Arc::clone(&mcp_manager)).with_registry(self.clone()))
                as Arc<dyn Tool>,
        )
        .await;
        self.register(
            "mcp_call".to_string(),
            Arc::new(mcp::McpCallTool::new(Arc::clone(&mcp_manager)).with_registry(self.clone()))
                as Arc<dyn Tool>,
        )
        .await;

        drop(current);
        let registry = self.clone();
        registry.finish_mcp_registration(mcp_manager, fresh, mcp_tool, event_tx, session_key)
    }

    async fn finish_mcp_registration(
        self,
        mcp_manager: Arc<RwLock<crate::mcp::McpManager>>,
        fresh: Option<crate::mcp::McpManager>,
        mcp_tool: Arc<dyn Tool>,
        mut event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::protocol::ServerEvent>>,
        session_id: Option<String>,
    ) {
        if let Some(fresh) = fresh {
            let mut manager = mcp_manager.write().await;
            let selected = self
                .tools
                .read()
                .await
                .get("mcp")
                .is_some_and(|current| Arc::ptr_eq(current, &mcp_tool));
            if !selected {
                return;
            }
            if manager.reconcile_config(fresh).await.is_err() {
                crate::logging::error("MCP configuration reconciliation failed");
                return;
            }
        }
        // Disabled servers remain configurable, but are not spawned or advertised (#436).
        let (enabled_count, disabled_count) = {
            let manager = mcp_manager.read().await;
            let enabled = manager
                .config()
                .servers
                .values()
                .filter(|cfg| cfg.is_enabled())
                .count();
            (enabled, manager.config().servers.len() - enabled)
        };

        if disabled_count > 0 {
            crate::logging::info(&format!(
                "MCP: {} disabled server(s) in config (kept, not spawned)",
                disabled_count
            ));
        }

        if enabled_count > 0 {
            crate::logging::info(&format!("MCP: Found {} server(s) in config", enabled_count));

            // Send immediate "connecting" status so the TUI shows loading state
            // Server names with count 0 means "connecting..."
            if let Some(ref tx) = event_tx {
                let server_names: Vec<String> = {
                    let manager = mcp_manager.read().await;
                    manager
                        .config()
                        .servers
                        .iter()
                        .filter(|(_, cfg)| cfg.is_enabled())
                        .map(|(name, _)| format!("{}:0", name))
                        .collect()
                };
                if tx
                    .send(crate::protocol::ServerEvent::McpStatus {
                        servers: server_names,
                    })
                    .is_err()
                {
                    event_tx = None;
                }
            }

            // Advertise cached proxies before connecting to avoid a prompt-cache
            // miss (#206). Uncached servers register after their handshake.
            let schema_cache = crate::mcp::McpSchemaCache::load();
            let mut advertised_servers: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            {
                let config_servers: Vec<(String, crate::mcp::McpServerConfig)> = {
                    let manager = mcp_manager.read().await;
                    manager
                        .config()
                        .servers
                        .iter()
                        .filter(|(_, cfg)| cfg.is_enabled())
                        .map(|(name, cfg)| (name.clone(), cfg.clone()))
                        .collect()
                };
                let mut advertised_tool_count = 0usize;
                let mut cached_tools = Vec::new();
                for (server, cfg) in &config_servers {
                    if let Some(cached) = schema_cache.tools_for(server, cfg) {
                        advertised_tool_count += cached.len();
                        cached_tools
                            .extend(cached.iter().cloned().map(|tool| (server.clone(), tool)));
                        advertised_servers.insert(server.clone());
                    }
                }
                let refreshed: Vec<_> = config_servers
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect();
                if !self
                    .refresh_mcp_tools_inner(
                        crate::mcp::create_mcp_tools_from_cached_many(
                            &cached_tools,
                            Arc::clone(&mcp_manager),
                        ),
                        &refreshed,
                        false,
                        Some(&mcp_tool),
                    )
                    .await
                {
                    return;
                }
                if advertised_tool_count > 0 {
                    crate::logging::info(&format!(
                        "MCP: advertised {} cached tool(s) from {} server(s) at spawn \
                     (connect-on-first-call); zero prompt-cache miss expected (#206)",
                        advertised_tool_count,
                        advertised_servers.len()
                    ));
                    // Reflect the advertised tools in the status indicator
                    // immediately so the UI shows them before connections settle.
                    if let Some(ref tx) = event_tx {
                        let mut counts: std::collections::BTreeMap<String, usize> =
                            std::collections::BTreeMap::new();
                        for (server, cfg) in &config_servers {
                            if let Some(cached) = schema_cache.tools_for(server, cfg) {
                                counts.insert(server.clone(), cached.len());
                            }
                        }
                        let servers: Vec<String> = counts
                            .into_iter()
                            .map(|(name, count)| format!("{}:{}", name, count))
                            .collect();
                        if tx
                            .send(crate::protocol::ServerEvent::McpStatus { servers })
                            .is_err()
                        {
                            event_tx = None;
                        }
                    }
                }
            }

            // Publish each handshake independently so a slow server cannot hide its peers.
            let registry = self.clone();
            tokio::spawn(async move {
                let configs: Vec<_> = mcp_manager
                    .read()
                    .await
                    .config()
                    .servers
                    .iter()
                    .filter(|(_, cfg)| cfg.is_enabled())
                    .map(|(name, cfg)| (name.clone(), cfg.clone()))
                    .collect();
                // Handshakes must advance even while publication waits behind a writer.
                // Dropping this pump cancels its unfinished connection tasks.
                let mut failed_servers: std::collections::BTreeSet<_> =
                    configs.iter().map(|(name, _)| name.clone()).collect();
                let mut connections = tokio::task::JoinSet::new();
                for (name, config) in configs {
                    let manager = Arc::clone(&mcp_manager);
                    connections.spawn(async move {
                        let manager = manager.read().await;
                        let result = if manager.config().servers.get(&name) == Some(&config) {
                            manager.connect(&name, &config).await
                        } else {
                            Err(anyhow::anyhow!(
                                "MCP configuration changed before connection"
                            ))
                        };
                        (name, result)
                    });
                }

                // Prune cache entries for servers no longer configured, once.
                {
                    let configured: Vec<String> = mcp_manager
                        .read()
                        .await
                        .config()
                        .servers
                        .keys()
                        .cloned()
                        .collect();
                    let mut cache = crate::mcp::McpSchemaCache::load();
                    if cache.retain_servers(&configured) {
                        cache.save();
                    }
                }
                let mut server_counts: std::collections::BTreeMap<String, usize> =
                    std::collections::BTreeMap::new();
                while let Some(joined) = connections.join_next().await {
                    let (name, result) = match joined {
                        Ok(result) => result,
                        Err(_) => {
                            crate::logging::warn("MCP connection task did not finish");
                            continue;
                        }
                    };
                    if let Err(error) = result {
                        crate::logging::event_rate_limited(
                            crate::logging::LogLevel::Error,
                            &format!("mcp_register_failed:{name}"),
                            std::time::Duration::from_secs(60),
                            "MCP_REGISTER_FAILED",
                            vec![("server", name), ("error", format!("{error:#}"))],
                        );
                        continue;
                    }
                    crate::logging::info(&format!("MCP: Connected to '{name}'"));

                    // Rebuild only this server's proxies to keep reload CPU bounded.
                    let handler_cpu = crate::server::thread_cpu_ms();
                    let handler_start = std::time::Instant::now();
                    let Some(defs) = mcp_manager.read().await.server_tools(&name).await else {
                        continue;
                    };
                    let defs_cpu = crate::server::thread_cpu_ms() - handler_cpu;
                    let tools = crate::mcp::create_mcp_tools_from_cached(
                        &name,
                        &defs,
                        Arc::clone(&mcp_manager),
                    );
                    // Status omits servers without tools.
                    if tools.is_empty() {
                        server_counts.remove(&name);
                    } else {
                        server_counts.insert(name.clone(), tools.len());
                    }
                    let build_cpu = crate::server::thread_cpu_ms() - handler_cpu;
                    // A replaced registration must never republish removed tools.
                    if !registry
                        .refresh_mcp_tools_inner(
                            tools,
                            std::slice::from_ref(&name),
                            true,
                            Some(&mcp_tool),
                        )
                        .await
                    {
                        // Drain owned handshakes so shared pool leaders still finish.
                        continue;
                    }
                    failed_servers.remove(&name);
                    let refresh_cpu = crate::server::thread_cpu_ms() - handler_cpu;

                    let refresh_ms = handler_start.elapsed().as_millis();
                    // Cache empty catalogs too, so startup cannot advertise removed tools.
                    let config = mcp_manager
                        .read()
                        .await
                        .config()
                        .servers
                        .get(&name)
                        .cloned();
                    if let Some(config) = config
                        && crate::mcp::McpSchemaCache::sync_server(&name, &config, &defs)
                    {
                        crate::logging::info(
                            "MCP: updated on-disk tool-schema cache from live connection (#206)",
                        );
                    }

                    crate::logging::info(&format!(
                        "[TIMING] mcp_connected: server={}, tools={}, refresh={}ms, total={}ms, cpu~{:.0}ms (defs~{:.0} build~{:.0} refresh~{:.0})",
                        name,
                        server_counts.get(&name).copied().unwrap_or(0),
                        refresh_ms,
                        handler_start.elapsed().as_millis(),
                        crate::server::thread_cpu_ms() - handler_cpu,
                        defs_cpu,
                        build_cpu,
                        refresh_cpu,
                    ));
                    if let Some(ref tx) = event_tx {
                        let servers: Vec<String> = server_counts
                            .iter()
                            .map(|(name, count)| format!("{}:{}", name, count))
                            .collect();
                        if tx
                            .send(crate::protocol::ServerEvent::McpStatus { servers })
                            .is_err()
                        {
                            event_tx = None;
                        }
                    }
                }
                if let (Some(tx), Some(session_id)) = (event_tx, session_id) {
                    let current = registry.tools.read().await;
                    if current
                        .get("mcp")
                        .is_some_and(|current| Arc::ptr_eq(current, &mcp_tool))
                    {
                        notify_client(
                            &tx,
                            crate::protocol::ServerEvent::McpReady {
                                session_id,
                                tool_count: server_counts.values().sum(),
                                failed_servers: failed_servers.into_iter().collect(),
                            },
                        );
                    }
                }
            });
        } else if let (Some(tx), Some(session_id)) = (event_tx, session_id) {
            let current = self.tools.read().await;
            if current
                .get("mcp")
                .is_some_and(|current| Arc::ptr_eq(current, &mcp_tool))
            {
                notify_client(
                    &tx,
                    crate::protocol::ServerEvent::McpReady {
                        session_id,
                        tool_count: 0,
                        failed_servers: Vec::new(),
                    },
                );
            }
        }
    }
}

#[cfg(test)]
#[path = "registry_mcp_tests.rs"]
mod tests;
