#![cfg_attr(test, allow(clippy::await_holding_lock))]

use super::debug_jobs::{DebugJob, maybe_start_async_debug_job};
use super::{ServerIdentity, SessionControlHandle, SessionInterruptQueues};
use crate::agent::Agent;
use crate::build;
use crate::mcp::McpConfig;
use anyhow::Result;
use jcode_agent_runtime::{InterruptSignal, SoftInterruptSource};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};

use super::SessionAgents;

/// A provider-only switch should use the same catalog as the model picker.
/// Select the exact login, rather than redispatching a bare model name (which
/// can be served by several different providers).
fn debug_provider_route(
    provider: &str,
    mut routes: Vec<jcode_provider_core::ModelRoute>,
    claude_exhausted: bool,
) -> Result<jcode_provider_core::RouteSelection> {
    use jcode_provider_core::ModelRouteApiMethod as Method;
    routes.retain(|route| {
        let method = route.api_method_kind();
        match provider {
            "claude" | "anthropic" => method.is_anthropic_credential_route(),
            "openai" | "codex" => method.is_openai_credential_route(),
            "openrouter" => method == Method::OpenRouter,
            "cursor" => method == Method::Cursor,
            "copilot" => method == Method::Copilot,
            "gemini" => method == Method::CodeAssistOAuth,
            "antigravity" => method == Method::Antigravity,
            "grok-build" => method == Method::GrokBuild,
            "bedrock" => method == Method::Bedrock,
            _ => false,
        }
    });
    // Keep the subscription's existing quota fallback, without redirecting
    // an exhausted OAuth login to a metered key.
    if claude_exhausted
        && routes
            .iter()
            .any(|r| r.api_method_kind() == Method::ClaudeOAuth)
    {
        routes.retain(|r| {
            r.api_method_kind() == Method::ClaudeOAuth && r.model.starts_with("claude-sonnet-")
        });
    }
    let route = crate::auth::lifecycle::globally_preferred_default_route(&routes)
        .ok_or_else(|| anyhow::anyhow!("No eligible model for provider '{provider}'. Use available_models to check the catalog."))?;
    Ok(jcode_provider_core::RouteSelection::from_model_route(
        &route,
    ))
}

#[derive(Clone)]
pub(super) struct DebugInterruptContext {
    pub session_id: String,
    pub shutdown_signals: Arc<RwLock<HashMap<String, InterruptSignal>>>,
    pub soft_interrupt_queues: SessionInterruptQueues,
}

impl DebugInterruptContext {
    async fn control_handle(&self) -> Option<SessionControlHandle> {
        let queue = self
            .soft_interrupt_queues
            .read()
            .await
            .get(&self.session_id)
            .cloned()?;
        let signal = self
            .shutdown_signals
            .read()
            .await
            .get(&self.session_id)
            .cloned()?;
        Some(SessionControlHandle::cancel_only(
            self.session_id.clone(),
            queue,
            signal,
        ))
    }
}

pub(super) async fn resolve_debug_session(
    sessions: &SessionAgents,
    session_id: &Arc<RwLock<String>>,
    requested: Option<String>,
) -> Result<(String, Arc<Mutex<Agent>>)> {
    let sessions_guard = sessions.read().await;
    if let Some(id) = requested.filter(|id| !id.trim().is_empty()) {
        let agent = sessions_guard.get(&id).cloned().ok_or_else(|| {
            anyhow::anyhow!(
                "Unknown session_id '{}'. Live sessions: {}",
                id,
                describe_live_session_ids(&sessions_guard)
            )
        })?;
        return Ok((id, agent));
    }
    drop(sessions_guard);

    let id = default_debug_session_id(sessions, session_id).await?;
    let sessions_guard = sessions.read().await;
    let agent = sessions_guard.get(&id).cloned().ok_or_else(|| {
        anyhow::anyhow!(
            "Session '{}' ended while resolving the debug target. Live sessions: {}",
            id,
            describe_live_session_ids(&sessions_guard)
        )
    })?;
    Ok((id, agent))
}

/// Resolve the session a debug command targets when it names none.
///
/// The server-wide "current session" is the id the most recent connection was
/// created with. A client that then resumes another session leaves that id
/// behind as a temporary, so it can name a session that no longer exists
/// (issue #1650: `agent:info` failed with a freshly minted dead id). Only a
/// live current session is used. Otherwise a sole live session is the
/// unambiguous default, and anything else is an error naming the valid ids.
pub(super) async fn default_debug_session_id(
    sessions: &SessionAgents,
    session_id: &Arc<RwLock<String>>,
) -> Result<String> {
    let current = session_id.read().await.clone();
    let sessions_guard = sessions.read().await;
    if !current.is_empty() && sessions_guard.contains_key(&current) {
        return Ok(current);
    }
    if sessions_guard.len() == 1
        && let Some(id) = sessions_guard.keys().next()
    {
        return Ok(id.clone());
    }
    if sessions_guard.is_empty() {
        return Err(anyhow::anyhow!(
            "No active session found. Connect a client or provide session_id."
        ));
    }
    Err(anyhow::anyhow!(
        "No active session found as the default target ({}). Provide session_id. Live sessions: {}",
        if current.is_empty() {
            "none recorded".to_string()
        } else {
            format!("last recorded session '{}' is no longer live", current)
        },
        describe_live_session_ids(&sessions_guard)
    ))
}

fn describe_live_session_ids(sessions: &HashMap<String, Arc<Mutex<Agent>>>) -> String {
    if sessions.is_empty() {
        return "none".to_string();
    }
    let mut ids: Vec<&str> = sessions.keys().map(String::as_str).collect();
    ids.sort_unstable();
    ids.join(", ")
}

pub(super) fn debug_message_timeout_secs() -> Option<u64> {
    let raw = jcode_env::var("JCODE_DEBUG_MESSAGE_TIMEOUT_SECS").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let secs = trimmed.parse::<u64>().ok()?;
    if secs == 0 { None } else { Some(secs) }
}

pub(super) async fn run_debug_message_with_timeout(
    agent: Arc<Mutex<Agent>>,
    msg: &str,
    timeout_secs: u64,
) -> Result<String> {
    let msg = msg.to_string();
    let mut handle = crate::runtime_activity::spawn(async move {
        let mut agent = agent.lock().await;
        agent.run_once_capture(&msg).await
    })
    .ok_or_else(|| anyhow::anyhow!("Runtime is upgrading; debug message not accepted"))?;

    tokio::select! {
        join_result = &mut handle => {
            match join_result {
                Ok(result) => result,
                Err(e) => Err(anyhow::anyhow!("debug message task failed: {}", e)),
            }
        }
        _ = tokio::time::sleep(Duration::from_secs(timeout_secs)) => {
            handle.abort();
            Err(anyhow::anyhow!(
                "debug message timed out after {}s",
                timeout_secs
            ))
        }
    }
}

pub(super) async fn execute_debug_command(
    agent: Arc<Mutex<Agent>>,
    command: &str,
    debug_jobs: Arc<RwLock<HashMap<String, DebugJob>>>,
    server_identity: Option<&ServerIdentity>,
    interrupt_context: Option<DebugInterruptContext>,
) -> Result<String> {
    let trimmed = command.trim();

    if let Some(output) =
        maybe_start_async_debug_job(Arc::clone(&agent), trimmed, Arc::clone(&debug_jobs)).await?
    {
        return Ok(output);
    }

    if trimmed.starts_with("swarm_message:") {
        let msg = trimmed.strip_prefix("swarm_message:").unwrap_or("").trim();
        if msg.is_empty() {
            return Err(anyhow::anyhow!("swarm_message: requires content"));
        }

        let final_text = super::run_swarm_message(agent.clone(), msg).await?;
        return Ok(final_text);
    }

    if trimmed.starts_with("message:") {
        let msg = trimmed.strip_prefix("message:").unwrap_or("").trim();
        if let Some(timeout_secs) = debug_message_timeout_secs() {
            return run_debug_message_with_timeout(agent, msg, timeout_secs).await;
        }
        let mut agent = agent.lock().await;
        let output = agent.run_once_capture(msg).await?;
        return Ok(output);
    }

    if trimmed.starts_with("queue_interrupt:") {
        let content = trimmed
            .strip_prefix("queue_interrupt:")
            .unwrap_or("")
            .trim();
        if content.is_empty() {
            return Err(anyhow::anyhow!("queue_interrupt: requires content"));
        }
        let agent = agent.lock().await;
        agent.queue_soft_interrupt(
            content.to_string(),
            Vec::new(),
            false,
            SoftInterruptSource::User,
        );
        return Ok("queued".to_string());
    }

    if trimmed.starts_with("queue_interrupt_urgent:") {
        let content = trimmed
            .strip_prefix("queue_interrupt_urgent:")
            .unwrap_or("")
            .trim();
        if content.is_empty() {
            return Err(anyhow::anyhow!("queue_interrupt_urgent: requires content"));
        }
        let agent = agent.lock().await;
        agent.queue_soft_interrupt(
            content.to_string(),
            Vec::new(),
            true,
            SoftInterruptSource::User,
        );
        return Ok("queued (urgent)".to_string());
    }

    if trimmed.starts_with("tool:") {
        let raw = trimmed.strip_prefix("tool:").unwrap_or("").trim();
        if raw.is_empty() {
            return Err(anyhow::anyhow!("tool: requires a tool name"));
        }
        let mut parts = raw.splitn(2, |c: char| c.is_whitespace());
        let name = parts.next().unwrap_or("").trim();
        let input_raw = parts.next().unwrap_or("").trim();
        let input = if input_raw.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str::<serde_json::Value>(input_raw)?
        };
        let agent = agent.lock().await;
        let output = agent.execute_tool(name, input).await?;
        let payload = serde_json::json!({
            "output": output.output,
            "title": output.title,
            "metadata": output.metadata,
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "history" {
        let agent = agent.lock().await;
        let history = agent.get_history();
        return Ok(serde_json::to_string_pretty(&history).unwrap_or_else(|_| "[]".to_string()));
    }

    if trimmed == "tools" {
        let agent = agent.lock().await;
        let tools = agent.tool_names().await;
        return Ok(serde_json::to_string_pretty(&tools).unwrap_or_else(|_| "[]".to_string()));
    }

    if trimmed == "tools:full" {
        let agent = agent.lock().await;
        let definitions = agent.tool_definitions_for_debug().await;
        return Ok(serde_json::to_string_pretty(&definitions).unwrap_or_else(|_| "[]".to_string()));
    }

    if trimmed == "mcp" || trimmed == "mcp:servers" {
        let agent = agent.lock().await;
        let tool_names = agent.tool_names().await;
        let mut connected: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for name in tool_names {
            if let Some(rest) = name.strip_prefix("mcp__") {
                let mut parts = rest.splitn(2, "__");
                if let (Some(server), Some(tool)) = (parts.next(), parts.next()) {
                    connected
                        .entry(server.to_string())
                        .or_default()
                        .push(tool.to_string());
                }
            }
        }
        for tools in connected.values_mut() {
            tools.sort();
        }
        let connected_servers: Vec<String> = connected.keys().cloned().collect();

        let config = McpConfig::load();
        let config_path = if let Ok(jcode_dir) = crate::storage::jcode_dir() {
            let path = jcode_dir.join("mcp.json");
            if path.exists() {
                Some(path.to_string_lossy().to_string())
            } else {
                None
            }
        } else {
            None
        };
        let mut configured_servers: Vec<String> = config.servers.keys().cloned().collect();
        configured_servers.sort();

        return Ok(serde_json::to_string_pretty(&serde_json::json!({
            "config_path": config_path,
            "configured_servers": configured_servers,
            "connected_servers": connected_servers,
            "connected_tools": connected,
        }))
        .unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "mcp:tools" {
        let agent = agent.lock().await;
        let tool_names = agent.tool_names().await;
        let mcp_tools: Vec<&str> = tool_names
            .iter()
            .filter(|name| name.starts_with("mcp__"))
            .map(|name| name.as_str())
            .collect();
        return Ok(serde_json::to_string_pretty(&mcp_tools).unwrap_or_else(|_| "[]".to_string()));
    }

    if let Some(rest) = trimmed.strip_prefix("mcp:connect:") {
        let (server_name, config_json) = match rest.find(' ') {
            Some(idx) => (rest[..idx].trim(), &rest[idx + 1..]),
            None => {
                return Err(anyhow::anyhow!(
                    "Usage: mcp:connect:<server> {{\"command\":\"...\",\"args\":[...]}}"
                ));
            }
        };
        let mut input: serde_json::Value = serde_json::from_str(config_json)
            .map_err(|e| anyhow::anyhow!("Invalid JSON: {}", e))?;
        input["action"] = serde_json::json!("connect");
        input["server"] = serde_json::json!(server_name);
        let agent = agent.lock().await;
        let result = agent.execute_tool("mcp", input).await?;
        return Ok(result.output);
    }

    if let Some(server_name) = trimmed.strip_prefix("mcp:disconnect:") {
        let server_name = server_name.trim();
        let input = serde_json::json!({"action": "disconnect", "server": server_name});
        let agent = agent.lock().await;
        let result = agent.execute_tool("mcp", input).await?;
        return Ok(result.output);
    }

    if trimmed == "mcp:reload" {
        let input = serde_json::json!({"action": "reload"});
        let mut agent = agent.lock().await;
        let result = agent.execute_tool("mcp", input).await?;
        agent.unlock_tools();
        return Ok(result.output);
    }

    if let Some(rest) = trimmed.strip_prefix("mcp:call:") {
        let (tool_path, args_json) = match rest.find(' ') {
            Some(idx) => (rest[..idx].trim(), rest[idx + 1..].trim()),
            None => (rest.trim(), "{}"),
        };
        let mut parts = tool_path.splitn(2, ':');
        let server = parts.next().unwrap_or("");
        let tool = parts
            .next()
            .ok_or_else(|| anyhow::anyhow!("Usage: mcp:call:<server>:<tool> <json>"))?;
        let tool_name = format!("mcp__{}__{}", server, tool);
        let input: serde_json::Value =
            serde_json::from_str(args_json).map_err(|e| anyhow::anyhow!("Invalid JSON: {}", e))?;
        let agent = agent.lock().await;
        let result = agent.execute_tool(&tool_name, input).await?;
        return Ok(result.output);
    }

    if trimmed == "cancel" {
        let content = "[CANCELLED] Generation cancelled via debug socket".to_string();
        let mut delivered_without_agent_lock = false;

        if let Some(control) = match &interrupt_context {
            Some(ctx) => ctx.control_handle().await,
            None => None,
        } {
            let _queued = control.queue_soft_interrupt(
                content.clone(),
                Vec::new(),
                true,
                SoftInterruptSource::User,
            );
            control.request_cancel();
            delivered_without_agent_lock = true;
        }

        if !delivered_without_agent_lock {
            let agent = agent.lock().await;
            agent.queue_soft_interrupt(content, Vec::new(), true, SoftInterruptSource::User);
            agent.request_graceful_shutdown();
        }
        return Ok(serde_json::json!({
            "status": "cancel_queued",
            "message": "Cancel signal sent - running generation should stop promptly"
        })
        .to_string());
    }

    if trimmed == "clear" || trimmed == "clear_history" {
        let mut agent = agent.lock().await;
        agent.clear();
        return Ok(serde_json::json!({
            "status": "cleared",
            "message": "Conversation history cleared"
        })
        .to_string());
    }

    if trimmed == "agent:context:prepare" {
        let mut agent = agent.lock().await;
        return Ok(serde_json::to_string_pretty(
            &agent.prepare_debug_context().await,
        )?);
    }

    if trimmed == "agent:context" {
        let agent = agent.lock().await;
        return Ok(serde_json::to_string_pretty(&agent.debug_context().await)?);
    }

    if trimmed == "agent:info" {
        let agent = agent.lock().await;
        let info = agent.debug_info();
        return Ok(serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "agent:memory" {
        let agent = agent.lock().await;
        let info = agent.debug_memory_profile();
        return Ok(serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "allocator" || trimmed == "allocator:info" {
        let info = crate::process_memory::allocator_info();
        return Ok(serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "allocator:purge" {
        let tuning = crate::process_memory::purge_allocator()?;
        let payload = serde_json::json!({
            "status": "ok",
            "action": "purge",
            "tuning": tuning,
            "allocator": crate::process_memory::allocator_info(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if let Some(ms) = trimmed.strip_prefix("allocator:decay:") {
        let ms = ms.trim();
        if ms.is_empty() {
            return Err(anyhow::anyhow!(
                "allocator:decay:<ms> requires a decay value in milliseconds"
            ));
        }
        let decay_ms: isize = ms.parse().map_err(|_| {
            anyhow::anyhow!("allocator:decay:<ms> requires an integer millisecond value")
        })?;
        let tuning = crate::process_memory::set_allocator_decay_ms(decay_ms, decay_ms)?;
        let payload = serde_json::json!({
            "status": "ok",
            "action": "set_decay",
            "dirty_decay_ms": decay_ms,
            "muzzy_decay_ms": decay_ms,
            "tuning": tuning,
            "allocator": crate::process_memory::allocator_info(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "allocator:profile:on" {
        crate::process_memory::set_allocator_profiling_active(true)?;
        let payload = serde_json::json!({
            "status": "ok",
            "profiling_active": true,
            "allocator": crate::process_memory::allocator_info(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "allocator:profile:off" {
        crate::process_memory::set_allocator_profiling_active(false)?;
        let payload = serde_json::json!({
            "status": "ok",
            "profiling_active": false,
            "allocator": crate::process_memory::allocator_info(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if let Some(prefix) = trimmed.strip_prefix("allocator:profile:prefix:") {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Err(anyhow::anyhow!(
                "allocator:profile:prefix: requires a prefix"
            ));
        }
        crate::process_memory::set_allocator_profile_prefix(prefix)?;
        let payload = serde_json::json!({
            "status": "ok",
            "prefix": prefix,
            "allocator": crate::process_memory::allocator_info(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "allocator:profile:dump" {
        let path = crate::process_memory::dump_allocator_profile(None)?;
        let payload = serde_json::json!({
            "status": "ok",
            "path": path,
            "allocator": crate::process_memory::allocator_info(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if let Some(path) = trimmed.strip_prefix("allocator:profile:dump ") {
        let path = path.trim();
        if path.is_empty() {
            return Err(anyhow::anyhow!("allocator:profile:dump requires a path"));
        }
        let output_path =
            crate::process_memory::dump_allocator_profile(Some(std::path::Path::new(path)))?;
        let payload = serde_json::json!({
            "status": "ok",
            "path": output_path,
            "allocator": crate::process_memory::allocator_info(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "last_response" {
        let agent = agent.lock().await;
        return Ok(agent
            .last_assistant_text()
            .unwrap_or_else(|| "last_response: none".to_string()));
    }

    if trimmed == "state" {
        let agent = agent.lock().await;
        let mut payload = serde_json::json!({
            "session_id": agent.session_id(),
            "messages": agent.message_count(),
            "is_canary": agent.is_canary(),
            "provider": agent.provider_name(),
            "model": agent.provider_model(),
            "upstream_provider": agent.last_upstream_provider(),
        });
        if let Some(identity) = server_identity {
            payload["server_name"] = serde_json::json!(identity.name);
            payload["server_icon"] = serde_json::json!(identity.icon);
            payload["server_version"] = serde_json::json!(identity.version);
        }
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "usage" {
        let agent = agent.lock().await;
        let usage = agent.last_usage();
        return Ok(serde_json::to_string_pretty(&usage).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "help" {
        return Ok(
            "debug commands: state, usage, history, tools, tools:full, mcp:servers, mcp:tools, mcp:connect:<server> <json>, mcp:disconnect:<server>, mcp:reload, mcp:call:<server>:<tool> <json>, last_response, message:<text>, message_async:<text>, swarm_message:<text>, swarm_message_async:<text>, tool:<name> <json>, queue_interrupt:<content>, queue_interrupt_urgent:<content>, agent:info, agent:context, agent:context:prepare, agent:memory, allocator, allocator:profile:on, allocator:profile:off, allocator:profile:prefix:<prefix>, allocator:profile:dump [path], jobs, job_status:<id>, job_wait:<id>, sessions, create_session, create_session:<path>, create_session:selfdev:<path>, set_model:<model>, set_provider:<name>, trigger_extraction, available_models, reload, help".to_string()
        );
    }

    if trimmed.starts_with("set_model:") {
        let model = trimmed.strip_prefix("set_model:").unwrap_or("").trim();
        if model.is_empty() {
            return Err(anyhow::anyhow!("set_model: requires a model name"));
        }
        let mut agent = agent.lock().await;
        agent.set_model(model)?;
        let payload = serde_json::json!({
            "model": agent.provider_model(),
            "provider": agent.provider_name(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed.starts_with("set_provider:") {
        let provider = trimmed
            .strip_prefix("set_provider:")
            .unwrap_or("")
            .trim()
            .to_lowercase();
        let claude_usage = crate::usage::get_sync();
        let claude_usage_exhausted =
            claude_usage.five_hour >= 0.99 && claude_usage.seven_day >= 0.99;
        let default_model = match provider.as_str() {
            "claude" | "anthropic" => {
                if claude_usage_exhausted {
                    "claude-sonnet-4-6"
                } else {
                    jcode_provider_core::DEFAULT_CLAUDE_MODEL
                }
            }
            "openai" | "codex" => jcode_provider_core::DEFAULT_OPENAI_MODEL,
            "openrouter" => "anthropic/claude-sonnet-4",
            "cursor" => "gpt-5",
            "cursor-acp" => "default",
            "copilot" => "copilot:claude-sonnet-4",
            "gemini" => "gemini-2.5-pro",
            "antigravity" => "default",
            _ => {
                return Err(anyhow::anyhow!(
                    "Unknown provider '{}'. Use: claude, openai, openrouter, cursor, cursor-acp, copilot, gemini, antigravity",
                    provider
                ));
            }
        };
        let model_spec = crate::provider::MultiProvider::model_switch_request_for_session_model(
            default_model,
            Some(&provider),
        );
        let mut agent = agent.lock().await;
        agent.set_model(&model_spec)?;
        crate::telemetry::record_provider_switch();
        let payload = serde_json::json!({
            "model": agent.provider_model(),
            "provider": agent.provider_name(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "trigger_extraction" {
        let agent = agent.lock().await;
        let count = agent.extract_session_memories().await;
        let payload = serde_json::json!({
            "extracted": count,
            "message_count": agent.message_count(),
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()));
    }

    if trimmed == "catalog_cache:stats" {
        return Ok(super::available_models_cache::stats().to_string());
    }
    if trimmed == "catalog_cache:clear" {
        super::available_models_cache::invalidate();
        return Ok(super::available_models_cache::stats().to_string());
    }
    if trimmed == "catalog_cache:reannounce" {
        crate::bus::Bus::global().publish(crate::bus::BusEvent::ModelsUpdated);
        return Ok(super::available_models_cache::stats().to_string());
    }
    if trimmed == "catalog_cache:invalidate" {
        super::available_models_cache::invalidate();
        // Reannounce without provider refresh or network I/O, so equivalent
        // connected clients exercise the same catalog broadcast path.
        crate::bus::Bus::global().publish(crate::bus::BusEvent::ModelsUpdated);
        return Ok(super::available_models_cache::stats().to_string());
    }

    if trimmed == "available_models" {
        let agent = agent.lock().await;
        let models = agent.available_models_display();
        return Ok(serde_json::to_string_pretty(&models).unwrap_or_else(|_| "[]".to_string()));
    }

    if trimmed == "reload" {
        let repo_dir = crate::build::get_repo_dir()
            .ok_or_else(|| anyhow::anyhow!("Could not find jcode repository directory"))?;

        let target_binary = crate::build::find_dev_binary(&repo_dir)
            .unwrap_or_else(|| build::release_binary_path(&repo_dir));
        if !target_binary.exists() {
            return Err(anyhow::anyhow!(format!(
                "No binary found at {}. Run 'jcode self-dev --build' first, or build with 'scripts/dev_cargo.sh build --profile selfdev -p jcode --bin jcode' and publish current.",
                target_binary.display()
            )));
        }

        let source = crate::build::current_source_state(&repo_dir)?;
        let hash = source.version_label.clone();
        let published = crate::build::publish_local_current_build_for_source(&repo_dir, &source)?;
        crate::build::smoke_test_server_binary(&published.versioned_path)?;
        crate::build::update_shared_server_symlink(&hash)?;
        crate::build::update_canary_symlink(&hash)?;

        let mut manifest = crate::build::BuildManifest::load()?;
        manifest.canary = Some(hash.clone());
        manifest.canary_status = Some(crate::build::CanaryStatus::Testing);
        manifest.save()?;

        let jcode_dir = crate::storage::jcode_dir()?;
        let info_path = jcode_dir.join("reload-info");
        std::fs::write(&info_path, format!("reload:{}", hash))?;

        let _request_id = super::send_reload_signal(hash.clone(), None, false);

        return Ok(format!(
            "Reload signal sent for build {}. Server will restart.",
            hash
        ));
    }

    Err(anyhow::anyhow!("Unknown debug command '{}'", trimmed))
}

#[cfg(test)]
mod tests {
    use super::{DebugInterruptContext, execute_debug_command};
    use crate::agent::Agent;
    use crate::provider::{EventStream, Provider};
    use crate::tool::Registry;
    use anyhow::Result;
    use async_trait::async_trait;
    use jcode_agent_runtime::InterruptSignal;
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::sync::{Mutex as AsyncMutex, RwLock};

    #[test]
    fn debug_provider_selection_uses_eligible_releases_on_the_requested_login() {
        let pick = |provider: &str, exhausted| {
            let routes = [
                ("claude-oauth@work", "claude-opus-5-5", true),
                ("claude-oauth@work", "claude-sonnet-4-6", true),
                ("claude-oauth@work", "claude-opus-99-10", true),
                ("claude-oauth@work", "claude-opus-100", false),
                ("anthropic-api-key", "claude-opus-101", true),
                ("copilot", "claude-opus-102.1", true),
                ("jcode-subscription", "gpt-99", true),
            ]
            .map(
                |(method, model, available)| jcode_provider_core::ModelRoute {
                    model: model.into(),
                    api_method: method.into(),
                    provider: "fixture".into(),
                    available,
                    detail: String::new(),
                    usage: None,
                    cheapness: None,
                },
            );
            super::debug_provider_route(provider, routes.into(), exhausted)
                .map(|r| r.routed_model_spec())
        };
        assert_eq!(
            pick("anthropic", false).unwrap(),
            "claude-oauth@work:claude-opus-99-10"
        );
        assert_eq!(
            pick("claude", true).unwrap(),
            "claude-oauth@work:claude-sonnet-4-6"
        );
        assert_eq!(pick("copilot", false).unwrap(), "copilot:claude-opus-102.1");
        assert!(pick("openai", false).is_err());
    }

    /// Serialize env mutation on the *shared* process-wide test lock.
    ///
    /// Env vars are per-process, so a private mutex here would only exclude
    /// other tests in this module while racing every other test that mutates
    /// the environment (notably the `IsolatedHome` users in `reload_recovery`,
    /// which set `JCODE_HOME` under `storage::lock_test_env`). Two mutexes
    /// guarding one global serialize nothing, which showed up as a rotating set
    /// of failures under `cargo test` that all passed with `--test-threads=1`
    /// (issue #593). Everything touching the environment must share one lock.
    fn lock_env() -> std::sync::MutexGuard<'static, ()> {
        crate::storage::lock_test_env()
    }

    struct EnvGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let original = jcode_env::var_os(key);
            crate::env::set_var(key, value);
            Self { key, original }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(value) = &self.original {
                crate::env::set_var(self.key, value);
            } else {
                crate::env::remove_var(self.key);
            }
        }
    }

    struct TestProvider;

    #[async_trait]
    impl Provider for TestProvider {
        async fn complete(
            &self,
            _messages: &[crate::message::Message],
            _tools: &[crate::message::ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<EventStream> {
            Err(anyhow::anyhow!(
                "test provider complete should not be called in debug command tests"
            ))
        }

        fn name(&self) -> &str {
            "test"
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self)
        }
    }

    #[tokio::test]
    async fn debug_agent_context_inspects_modes_without_inference_or_locking() {
        let _env_lock = lock_env();
        let home = tempfile::tempdir().unwrap();
        let _home = EnvGuard::set("JCODE_HOME", home.path().to_str().unwrap());
        let provider: Arc<dyn Provider> = Arc::new(TestProvider);
        let registry = Registry::new(provider.clone()).await;
        let mut agent =
            Agent::new_with_initial_working_dir(provider, registry, home.path().to_str());
        agent.set_system_prompt("debug context sentinel");
        let agent = Arc::new(AsyncMutex::new(agent));
        let jobs = Arc::new(RwLock::new(HashMap::new()));
        let before = agent.lock().await.debug_info()["session"].clone();
        for _ in 0..2 {
            let output =
                execute_debug_command(agent.clone(), "agent:context", jobs.clone(), None, None)
                    .await
                    .unwrap();
            let context: serde_json::Value = serde_json::from_str(&output).unwrap();
            assert_eq!(context["mode"], "regular");
            assert_eq!(context["system_prompt"]["static"], "debug context sentinel");
            assert_eq!(context["system_prompt"]["dynamic"], "");
            assert_eq!(context["tools_locked"], false);
            assert!(context["locked_tool_names"].is_null());
            assert_eq!(context["effective_tools"], context["current_tools"]);
            assert_eq!(agent.lock().await.debug_info()["session"], before);
        }
        let output = execute_debug_command(
            agent.clone(),
            "agent:context:prepare",
            jobs.clone(),
            None,
            None,
        )
        .await
        .unwrap();
        let prepared: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(prepared["tools_locked"], true);
        assert_eq!(prepared["prepared_tools"], prepared["effective_tools"]);
        let inspected = agent.lock().await.debug_context().await;
        assert_eq!(inspected["effective_tools"], prepared["prepared_tools"]);
        assert_eq!(
            inspected["locked_tool_names"],
            prepared["locked_tool_names"]
        );
        agent.lock().await.set_canary("self-dev");
        assert_eq!(agent.lock().await.debug_context().await["mode"], "cli");

        let desktop = home.path().join("desktop-checkout");
        std::fs::create_dir_all(desktop.join("crates/jcode-desktop-ui/src")).unwrap();
        std::fs::write(
            desktop.join("Cargo.toml"),
            "[package]\nname = \"jcode-desktop\"\n",
        )
        .unwrap();
        std::fs::write(
            desktop.join("crates/jcode-desktop-ui/Cargo.toml"),
            "[package]\nname = \"jcode-desktop-ui\"\n",
        )
        .unwrap();
        agent
            .lock()
            .await
            .set_working_dir(desktop.to_str().unwrap());
        let context = agent.lock().await.debug_context().await;
        assert_eq!(
            context["mode"], "desktop",
            "Desktop takes priority over canary"
        );
        assert_eq!(context["tools_locked"], false);
    }

    #[tokio::test]
    async fn debug_tool_selfdev_reload_returns_promptly_for_direct_execution() {
        let _env_lock = lock_env();
        let _test_session = EnvGuard::set("JCODE_TEST_SESSION", "1");
        let _debug_control = EnvGuard::set("JCODE_DEBUG_CONTROL", "1");

        let repo = tempfile::tempdir().expect("repo fixture");
        std::fs::create_dir(repo.path().join(".git")).expect("git marker");
        std::fs::write(
            repo.path().join("Cargo.toml"),
            "[package]\nname = \"jcode\"\n",
        )
        .expect("manifest");
        let _repo = EnvGuard::set(
            "JCODE_REPO_DIR",
            repo.path().to_str().expect("UTF-8 fixture"),
        );

        let mut reload_rx = crate::server::subscribe_reload_signal_for_tests();

        let provider: Arc<dyn Provider> = Arc::new(TestProvider);
        let registry = Registry::new(provider.clone()).await;
        registry.register_selfdev_tools().await;

        let mut agent = Agent::new(provider, registry);
        agent.set_canary("self-dev");
        let agent = Arc::new(AsyncMutex::new(agent));

        let debug_jobs = Arc::new(RwLock::new(HashMap::new()));
        let started = Instant::now();
        let ack_task = tokio::spawn(async move {
            loop {
                if let Some(signal) = reload_rx.borrow_and_update().clone() {
                    crate::server::acknowledge_reload_signal(&signal);
                    return;
                }
                reload_rx
                    .changed()
                    .await
                    .expect("reload signal channel should remain open");
            }
        });
        let output = tokio::time::timeout(
            Duration::from_secs(2),
            execute_debug_command(
                agent,
                r#"tool:selfdev {"action":"reload"}"#,
                debug_jobs,
                None,
                None,
            ),
        )
        .await
        .expect("debug selfdev reload should not hang")
        .expect("debug selfdev reload should succeed");
        // Bound the ack wait: the reload must have emitted a signal for the
        // acker to observe. If a regression makes `do_reload` short-circuit
        // before `send_reload_signal` (e.g. the old "No binary found" path),
        // this would otherwise hang forever instead of failing the test.
        tokio::time::timeout(Duration::from_secs(2), ack_task)
            .await
            .expect("reload signal was never emitted (ack task hung)")
            .expect("reload ack task should complete");

        assert!(
            started.elapsed() < Duration::from_secs(2),
            "debug selfdev reload took too long"
        );
        assert!(
            output.contains("Reload acknowledged") || output.contains("Server is restarting now"),
            "expected reload acknowledgement output, got: {}",
            output
        );
    }

    #[tokio::test]
    async fn debug_cancel_does_not_wait_for_busy_agent_lock() {
        let provider: Arc<dyn Provider> = Arc::new(TestProvider);
        let registry = Registry::new(provider.clone()).await;
        let agent = Arc::new(AsyncMutex::new(Agent::new(provider, registry)));
        let session_id = agent.lock().await.session_id().to_string();

        let queue = Arc::new(std::sync::Mutex::new(Vec::new()));
        let signal = InterruptSignal::new();
        let shutdown_signals = Arc::new(RwLock::new(HashMap::from([(
            session_id.clone(),
            signal.clone(),
        )])));
        let soft_interrupt_queues = Arc::new(RwLock::new(HashMap::from([(
            session_id.clone(),
            queue.clone(),
        )])));

        let _busy_agent_lock = agent.lock().await;
        let output = tokio::time::timeout(
            Duration::from_millis(200),
            execute_debug_command(
                Arc::clone(&agent),
                "cancel",
                Arc::new(RwLock::new(HashMap::new())),
                None,
                Some(DebugInterruptContext {
                    session_id,
                    shutdown_signals,
                    soft_interrupt_queues,
                }),
            ),
        )
        .await
        .expect("debug cancel should not block on the busy agent lock")
        .expect("debug cancel should succeed");

        assert!(output.contains("cancel_queued"));
        assert!(signal.is_set());
        let pending = queue.lock().expect("queue lock should not be poisoned");
        assert_eq!(pending.len(), 1);
        assert!(pending[0].urgent);
    }
}
