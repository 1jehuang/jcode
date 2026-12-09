//! Structured MCP inspection and explicit user controls. Models cannot grant trust.
use super::*;

fn display_text(text: &str, config: Option<&McpServerConfig>) -> String {
    let text = config.map_or_else(
        || crate::message::redact_secrets(text),
        |config| config.redact_values(text),
    );
    crate::project_trust::safe_terminal_text(&text.chars().take(4096).collect::<String>())
}

fn source_scope(source: &str) -> &'static str {
    match source {
        "~/.claude.json [project]" => "local",
        ".mcp.json" | ".jcode/mcp.json" | ".claude/mcp.json" => "project",
        source if source.starts_with('~') => "user",
        _ => "dynamic",
    }
}

impl McpManagementTool {
    pub fn new(manager: Arc<RwLock<McpManager>>) -> Self {
        Self {
            manager,
            registry: None,
            connection_changes: Default::default(),
        }
    }

    pub fn with_registry(mut self, registry: crate::tool::Registry) -> Self {
        self.registry = Some(registry.downgrade());
        self
    }

    pub(super) async fn inspect_servers(&self) -> Result<Value> {
        let manager = self.manager.read().await;
        let connected = manager.connected_servers().await;
        let tools = manager.all_tools().await;
        let aliases = crate::mcp::dispatch_names(&tools);
        let errors = manager.last_errors().await;
        let config = manager.config();
        let registry = self.registry.as_ref().and_then(|r| r.upgrade());
        let project = manager.project_dir();
        let pending_sources = manager.project_sources();
        let project_review = project
            .map(crate::mcp::project_mcp_review)
            .transpose()?
            .flatten();
        let mut names: std::collections::BTreeSet<&str> =
            config.servers.keys().map(String::as_str).collect();
        names.extend(connected.iter().map(String::as_str));
        if let Some(review) = &project_review {
            names.extend(review.servers.iter().map(|server| server.name.as_str()));
        }
        let mut servers = Vec::new();
        for name in names {
            let cfg = config.servers.get(name);
            let current = manager.project_approval_is_current(name);
            let live = connected.iter().any(|server| server == name) && current;
            let pending = cfg.is_none()
                && project_review
                    .as_ref()
                    .is_some_and(|review| review.servers.iter().any(|server| server.name == name));
            let error = errors.get(name);
            let status = if pending || !current {
                "needs approval"
            } else if live {
                "connected"
            } else if error.is_some_and(|e| {
                e.contains("requires authorization") || e.contains("jcode mcp login")
            }) {
                "needs authentication"
            } else if error.is_some() {
                "failed"
            } else if cfg.is_some_and(|c| !c.is_enabled()) {
                "disabled"
            } else {
                "not connected"
            };
            let server_tools: Vec<Value> = tools.iter().zip(&aliases).filter(|((owner, _), _)| owner == name && live)
                .map(|((_, tool), fallback)| json!({
                    "name":tool.name,
                    "callable":registry.as_ref().and_then(|r| r.mcp_alias(name, &tool.name)).unwrap_or_else(|| fallback.clone()),
                    "description":tool.description,"input_schema":tool.input_schema,"annotations":tool.annotations
                })).collect();
            let source = config
                .sources
                .get(name)
                .or_else(|| pending_sources.get(name))
                .map(String::as_str)
                .unwrap_or(if pending {
                    "project"
                } else {
                    "added this session"
                });
            let scope = if pending {
                "project"
            } else {
                source_scope(source)
            };
            let location = if source == "~/.jcode/mcp.json" {
                crate::storage::jcode_dir()?
                    .join("mcp.json")
                    .display()
                    .to_string()
            } else if source == "~/.claude.json [project]" {
                format!(
                    "{} [project: {}]",
                    crate::storage::user_home_path(".claude.json")?.display(),
                    project
                        .ok_or_else(|| anyhow::anyhow!("Project MCP provenance has no directory"))?
                        .display()
                )
            } else if let Some(relative) = source.strip_prefix("~/") {
                crate::storage::user_home_path(relative)?
                    .display()
                    .to_string()
            } else if scope == "project" {
                project
                    .ok_or_else(|| anyhow::anyhow!("Project MCP provenance has no directory"))?
                    .join(source)
                    .display()
                    .to_string()
            } else {
                source.to_owned()
            };
            let auth = match cfg.filter(|c| c.is_remote()) {
                Some(cfg)
                    if cfg
                        .headers
                        .keys()
                        .any(|key| key.eq_ignore_ascii_case("authorization")) =>
                {
                    Some("static header")
                }
                Some(cfg) => match crate::mcp::oauth::status(cfg.url.as_deref().unwrap_or("")) {
                    Ok(status) => Some(if status.logged_in {
                        "credentials stored"
                    } else {
                        "not authenticated"
                    }),
                    Err(_) => Some("credential store unavailable"),
                },
                None => None,
            };
            servers.push(json!({"name":name,"status":status,"enabled":cfg.is_none_or(McpServerConfig::is_enabled) && current,"configured":cfg.is_some(),
                "error":error.map(|e|display_text(e,cfg)),
                "transport":cfg.map(|c|c.remote_transport().map_or("stdio",|t|t.label())).or(pending.then_some("stdio")),
                "target":cfg.map(|c|display_text(&c.redacted_target(),Some(c))),
                "source":display_text(source,None),"scope":scope,"config_location":display_text(&location,None),
                "auth":auth,"auth_scope":cfg.filter(|c|c.is_remote()).map(|_|"endpoint"),
                "auth_resource":cfg.filter(|c|c.is_remote()).and_then(|c|c.url.as_deref()).map(crate::mcp::oauth::canonical_resource),"tools":server_tools}));
        }
        let approval = if let (Some(root), Some(review)) = (project, project_review) {
            let scope = crate::mcp::mcp_scope_review(root)?.ok_or_else(|| {
                anyhow::anyhow!("Project MCP review changed; refresh before approving")
            })?;
            anyhow::ensure!(
                scope.digest == format!("sha256:{}", review.fingerprint),
                "Project MCP review changed; refresh before approving"
            );
            let root = review.project_root.to_str().ok_or_else(|| {
                anyhow::anyhow!("MCP project root cannot be represented over this connection")
            })?;
            Some(
                json!({"root":root,"digest":scope.digest,"scope":"mcp","item_count":scope.item_count,
                "lines":scope.lines,"redacted":scope.redacted,"trusted":crate::mcp::project_mcp_is_trusted(&review)}),
            )
        } else {
            None
        };
        Ok(json!({"servers":servers,"project_approval":approval}))
    }

    pub async fn runtime_command(&self, args: &[String]) -> Result<(Value, String)> {
        let _change = match args.first().map(String::as_str) {
            Some(
                "reconnect" | "disconnect" | "clear_auth" | "approve_project" | "revoke_project",
            ) => Some(self.connection_changes.lock().await),
            _ => None,
        };
        let message = match args {
            [] => String::new(),
            [action] if action == "inspect" => String::new(),
            [action, root, digest]
                if matches!(action.as_str(), "approve_project" | "revoke_project") =>
            {
                let mut manager = self.manager.write().await;
                let project = manager
                    .project_dir()
                    .ok_or_else(|| anyhow::anyhow!("This session has no project directory"))?;
                let review = crate::mcp::project_mcp_review(project)?
                    .ok_or_else(|| anyhow::anyhow!("No project command servers to review"))?;
                anyhow::ensure!(
                    review.project_root.to_str() == Some(root)
                        && format!("sha256:{}", review.fingerprint) == *digest,
                    "Project MCP review changed; refresh and review the current snapshot before approving"
                );
                if action == "approve_project" {
                    crate::mcp::trust_project_mcp(&review)?;
                } else {
                    crate::mcp::revoke_project_mcp(project)?;
                }
                let (_, failures) = manager.reload_session().await?;
                drop(manager);
                if let Some(registry) = self.registry.as_ref().and_then(|r| r.upgrade()) {
                    registry
                        .reconcile_mcp_tools(
                            crate::mcp::create_mcp_tools(self.manager.clone()).await,
                        )
                        .await;
                }
                format!(
                    "Project MCP scope {} for this exact snapshot; {} connection failure(s).",
                    if action == "approve_project" {
                        "approved"
                    } else {
                        "revoked"
                    },
                    failures.len()
                )
            }
            [action, name] if action == "disconnect" => {
                self.manager.read().await.disconnect(name).await?;
                if let Some(registry) = self.registry.as_ref().and_then(|r| r.upgrade()) {
                    registry.unregister_mcp_server(name).await;
                }
                "Disconnected this session from the MCP server.".into()
            }
            [action, name, resource] if action == "clear_auth" => {
                let manager = self.manager.read().await;
                let config = manager.config().servers.get(name).ok_or_else(|| {
                    anyhow::anyhow!("MCP server is not configured in this session")
                })?;
                anyhow::ensure!(config.is_remote(), "Only HTTP/SSE MCP servers use OAuth");
                anyhow::ensure!(
                    !config
                        .headers
                        .keys()
                        .any(|key| key.eq_ignore_ascii_case("authorization")),
                    "Static Authorization headers must be edited in configuration"
                );
                let url = config
                    .url
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Remote server has no URL"))?;
                anyhow::ensure!(
                    !resource.is_empty() && crate::mcp::oauth::canonical_resource(url) == *resource,
                    "MCP authentication endpoint changed; refresh before clearing credentials"
                );
                crate::mcp::oauth::logout(url)?;
                manager.disconnect(name).await?;
                drop(manager);
                if let Some(registry) = self.registry.as_ref().and_then(|r| r.upgrade()) {
                    registry.unregister_mcp_server(name).await;
                }
                "Removed local OAuth credentials for this endpoint, including configurations that share it. This session is disconnected. Other active sessions may keep already loaded tokens; server-side authorization is unchanged.".into()
            }
            [action, name] if matches!(action.as_str(), "reconnect" | "authenticate") => {
                let manager = self.manager.read().await;
                let config = manager.config().servers.get(name).cloned().ok_or_else(|| {
                    anyhow::anyhow!("MCP server is not configured in this session")
                })?;
                if action == "authenticate" {
                    anyhow::ensure!(config.is_remote(), "Only HTTP/SSE MCP servers use OAuth");
                    // The callback listens on the daemon host; never open its browser from an SSH client.
                    anyhow::ensure!(
                        !config
                            .headers
                            .keys()
                            .any(|key| key.eq_ignore_ascii_case("authorization")),
                        "This MCP server uses a static Authorization header; edit its configuration to change authentication"
                    );
                    let mut command = vec!["jcode".to_owned()];
                    if let Some(directory) = manager.project_dir() {
                        command.extend(["--cwd".to_owned(), directory.to_str().ok_or_else(||anyhow::anyhow!("MCP project directory cannot be represented over this connection"))?.to_owned()]);
                    }
                    command.extend([
                        "mcp".to_owned(),
                        "login".to_owned(),
                        name.to_owned(),
                        "--no-browser".to_owned(),
                    ]);
                    drop(manager);
                    let mut data = self.inspect_servers().await?;
                    data["action_status"] = json!("requires_terminal");
                    data["login_command"] = json!(command);
                    return Ok((data,"Run the displayed command on the MCP host. For SSH, forward its displayed loopback callback port. No browser was opened and no credentials were changed.".into()));
                }
                // Report failed reconnects in the refreshed structured state.
                if let Err(error) = manager.reconnect(name, &config).await {
                    crate::logging::debug(&format!(
                        "MCP user reconnect failed: {}",
                        display_text(&format!("{error:#}"), Some(&config))
                    ));
                }
                let tools = match manager.server_tools(name).await {
                    Some(defs) => {
                        crate::mcp::create_mcp_tools_from_cached(name, &defs, self.manager.clone())
                    }
                    None => Vec::new(),
                };
                drop(manager);
                if let Some(registry) = self.registry.as_ref().and_then(|r| r.upgrade()) {
                    registry
                        .refresh_mcp_tools(tools, std::slice::from_ref(name))
                        .await;
                }
                "MCP reconnect completed; see the current server status.".into()
            }
            _ => anyhow::bail!(
                "Usage: mcp [inspect | reconnect <server> | disconnect <server> | authenticate <server> | clear_auth <server> <reviewed-endpoint> | approve_project <root> <digest> | revoke_project <root> <digest>]"
            ),
        };
        if !matches!(args.first().map(String::as_str), None | Some("inspect"))
            && let Some(registry) = self.registry.as_ref().and_then(|r| r.upgrade())
        {
            registry.note_user_mcp_change();
        }
        Ok((self.inspect_servers().await?, message))
    }
}

#[cfg(test)]
#[path = "mcp_runtime_tests.rs"]
mod tests;
