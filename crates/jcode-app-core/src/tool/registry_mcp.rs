use super::*;

impl Registry {
    pub(crate) async fn mcp_status(&self) -> crate::protocol::ServerEvent {
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        for tool in self.tools.read().await.values() {
            if let Some((server, _)) = tool.mcp_identity() {
                *counts.entry(server.to_owned()).or_default() += 1;
            }
        }
        crate::protocol::ServerEvent::McpStatus {
            servers: counts
                .into_iter()
                .map(|(server, count)| format!("{server}:{count}"))
                .collect(),
        }
    }

    /// User runtime controls use the session's actual manager, outside model tool dispatch.
    pub async fn mcp_runtime_command(&self, args: &[String]) -> Result<(Value, String)> {
        let controller = self
            .mcp_controller
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| anyhow::anyhow!("MCP management is not ready for this session"))?;
        crate::hooks::with_client_terminal_env(
            crate::hooks::current_client_terminal_env()
                .unwrap_or_else(|| self.client_terminal_env()),
            controller.runtime_command(args),
        )
        .await
    }

    pub(crate) fn set_client_terminal_env(&self, env: Vec<(String, String)>) {
        *self
            .client_terminal_env
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = env;
    }

    pub(crate) fn client_terminal_env(&self) -> Vec<(String, String)> {
        self.client_terminal_env
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Like [`Self::register_mcp_tools`], but resolves project-local MCP config
    /// (`.mcp.json`, `.jcode/mcp.json`, `.claude/mcp.json`) against
    /// `working_dir` instead of the server process cwd. Remote/client sessions
    /// must pass their session working directory here (issue #420).
    pub async fn register_mcp_tools_for_dir(
        &self,
        event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::protocol::ServerEvent>>,
        shared_pool: Option<std::sync::Arc<crate::mcp::SharedMcpPool>>,
        session_id: Option<String>,
        working_dir: Option<std::path::PathBuf>,
    ) {
        if let Some(env) = crate::hooks::current_client_terminal_env() {
            self.set_client_terminal_env(env);
        }
        use crate::mcp::McpManager;
        use std::sync::Arc;
        use tokio::sync::RwLock;

        let manager = match (shared_pool, session_id) {
            (Some(pool), Some(session_id)) => {
                McpManager::with_shared_pool_for_dir(pool, session_id, working_dir)
            }
            (_, Some(session_id)) => McpManager::for_session(session_id, working_dir),
            (_, None) => McpManager::new(),
        };
        let mcp_manager = Arc::new(RwLock::new(manager));
        let registry = self.downgrade();
        let weak_manager = Arc::downgrade(&mcp_manager);
        mcp_manager
            .write()
            .await
            .set_channel_catalog_installer(Arc::new(move |name, defs| {
                let registry = registry.upgrade();
                let manager = weak_manager.upgrade();
                Box::pin(async move {
                    let (Some(registry), Some(manager)) = (registry, manager) else {
                        return false;
                    };
                    registry
                        .refresh_connected_mcp_server(
                            crate::mcp::create_mcp_tools_from_cached(&name, &defs, manager),
                            &name,
                        )
                        .await;
                    true
                })
            }));

        // Register MCP management tool immediately (with registry for dynamic tool registration)
        let mcp_tool = Arc::new(
            mcp::McpManagementTool::new(Arc::clone(&mcp_manager)).with_registry(self.clone()),
        );
        self.register("mcp".to_string(), mcp_tool.clone() as Arc<dyn Tool>)
            .await;
        *self
            .mcp_controller
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(&mcp_tool));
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

        // Check if we have enabled servers to connect to. Disabled servers stay
        // configured (visible to the mcp management tool, connectable by name)
        // but are not spawned, advertised, or shown as connecting (issue #436).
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
                if let Err(error) = tx.send(crate::protocol::ServerEvent::McpStatus {
                    servers: server_names,
                }) {
                    crate::logging::debug(&format!("MCP status receiver closed: {error}"));
                }
            }

            // Advertise-early: register proxy tools for each configured server
            // from the on-disk schema cache *before* connections settle, so the
            // first locked tool snapshot already contains MCP tools and we avoid
            // the intentional prompt-cache miss entirely (#206 Phase 2). The
            // proxies connect-on-first-call. Servers with no cached schemas yet
            // (cold start, or reconfigured) fall back to the post-connect
            // registration + one-shot late-register rebuild below.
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
                self.reconcile_mcp_tools(crate::mcp::create_mcp_tools_from_cached_many(
                    &cached_tools,
                    Arc::clone(&mcp_manager),
                ))
                .await;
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
                        if let Err(error) =
                            tx.send(crate::protocol::ServerEvent::McpStatus { servers })
                        {
                            crate::logging::debug(&format!("MCP status receiver closed: {error}"));
                        }
                    }
                }
            }

            // Publish each completed connection independently. A slow handshake
            // must not hide an already-connected peer until an entire batch ends.
            let registry = self.clone();
            tokio::spawn(crate::hooks::inherit_client_terminal_env(async move {
                use futures::StreamExt;

                let configs: Vec<_> = mcp_manager
                    .read()
                    .await
                    .config()
                    .servers
                    .iter()
                    .filter(|(_, cfg)| cfg.is_enabled())
                    .map(|(name, cfg)| (name.clone(), cfg.clone()))
                    .collect();
                let mut connections = futures::stream::FuturesUnordered::new();
                for (name, config) in configs {
                    let manager = Arc::clone(&mcp_manager);
                    connections.push(async move {
                        let result = manager.read().await.connect(&name, &config).await;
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
                while let Some((name, result)) = connections.next().await {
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

                    // Only this server changed. Rebuilding every server's
                    // proxies and re-reconciling the whole schema cache on each
                    // of ~13 connections per session made a reload storm spend
                    // most of its CPU here.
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
                    // Servers with no tools are not listed, matching the
                    // previous count-by-tool-identity status.
                    if tools.is_empty() {
                        server_counts.remove(&name);
                    } else {
                        server_counts.insert(name.clone(), tools.len());
                    }
                    let build_cpu = crate::server::thread_cpu_ms() - handler_cpu;
                    registry.refresh_connected_mcp_server(tools, &name).await;
                    // A `/mcp disconnect` that finished before the refresh above
                    // already unregistered; do not leave its tools behind.
                    if !mcp_manager.read().await.is_connected(&name).await {
                        registry.unregister_mcp_server(&name).await;
                        server_counts.remove(&name);
                        continue;
                    }
                    mcp_manager.read().await.activate_channel(&name).await;
                    let refresh_cpu = crate::server::thread_cpu_ms() - handler_cpu;

                    let refresh_ms = handler_start.elapsed().as_millis();
                    // Keep the on-disk schema cache in sync so the next spawn can
                    // advertise up-to-date tools with zero cache miss (#206).
                    // A connected server with zero tools is still cached so a
                    // later startup cannot advertise removed tools.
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
                    // Notify client of MCP status
                    if let Some(ref tx) = event_tx {
                        let servers: Vec<String> = server_counts
                            .iter()
                            .map(|(name, count)| format!("{}:{}", name, count))
                            .collect();
                        if let Err(error) =
                            tx.send(crate::protocol::ServerEvent::McpStatus { servers })
                        {
                            crate::logging::debug(&format!("MCP status receiver closed: {error}"));
                        }
                    }
                }
            }));
        }
    }
}
