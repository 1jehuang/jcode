use crate::agent::Agent;
use crate::provider::Provider;
use crate::server::{
    SessionInterruptQueues, SwarmMember, VersionedPlan, broadcast_swarm_status,
    register_background_tool_signal, register_session_interrupt_queue, swarm_id_for_session,
};
use crate::tool::Registry;
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, RwLock};

use super::SessionAgents;

/// Which memory store a headless session gets.
///
/// A bare `bool` here is one typo away from silently reintroducing #729, where
/// every real swarm worker was forced into throwaway test storage and could
/// never read what the session that spawned it remembered. Naming the two cases
/// makes the wrong one hard to pick by accident and obvious in review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeadlessMemoryScope {
    /// Real project/global memory, scoped to the session's working directory.
    /// Correct for swarm-spawned workers, which are real user sessions.
    RealProject,
    /// Throwaway isolated storage. Only for debug-socket admin sessions, where
    /// isolation is the entire point.
    IsolatedTest,
}

#[expect(
    clippy::too_many_arguments,
    reason = "headless session creation wires provider, global session, swarm state, interrupts, and MCP pool together"
)]
pub(super) async fn create_headless_session(
    sessions: &SessionAgents,
    global_session_id: &Arc<RwLock<String>>,
    provider_template: &Arc<dyn Provider>,
    command: &str,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    _swarm_coordinators: &Arc<RwLock<HashMap<String, String>>>,
    _swarm_plans: &Arc<RwLock<HashMap<String, VersionedPlan>>>,
    soft_interrupt_queues: &SessionInterruptQueues,
    selfdev_requested: bool,
    selection: super::comm_session::SwarmSpawnSelection,
    effort_override: Option<String>,
    account_pins: Option<std::collections::BTreeMap<String, jcode_provider_core::AccountPin>>,
    mcp_pool: Option<Arc<crate::mcp::SharedMcpPool>>,
    report_back_to_session_id: Option<String>,
    memory_scope: HeadlessMemoryScope,
) -> Result<String> {
    let _runtime_activity = crate::runtime_activity::global().try_enter()?;
    let memory_enabled = crate::config::config().features.memory;

    let working_dir = if let Some(path_str) = command.strip_prefix("create_session:") {
        let path_str = path_str.trim();
        if !path_str.is_empty() {
            Some(std::path::PathBuf::from(path_str))
        } else {
            None
        }
    } else {
        None
    };

    let model_request = selection.model.as_deref().map(|model| {
        crate::provider::MultiProvider::model_switch_request_for_session_route(
            model,
            selection.provider_key.as_deref(),
            selection.route_api_method.as_deref(),
        )
    });
    let captured = model_request
        .as_deref()
        .map(|model| {
            super::provider_control::captured_routes::capture_model(model, account_pins.as_ref())
        })
        .transpose()?
        .flatten();
    let protected_account = captured.is_some()
        || model_request.as_deref().is_some_and(|request| {
            request
                .split_once(':')
                .and_then(|(method, _)| {
                    crate::provider::account_routes::oauth_account_family(method)
                })
                .is_some_and(|kind| {
                    account_pins
                        .as_ref()
                        .is_some_and(|pins| pins.contains_key(kind.key()))
                })
        });
    let provider = provider_template.fork();
    let registry = Registry::new(provider.clone()).await;

    if memory_scope == HeadlessMemoryScope::IsolatedTest {
        registry.enable_memory_test_mode().await;
    }

    if selfdev_requested {
        registry.register_selfdev_tools().await;
    }

    registry
        .register_mcp_tools_for_dir(
            None,
            mcp_pool,
            Some("headless".to_string()),
            working_dir.clone(),
        )
        .await;

    let working_dir_string = working_dir
        .as_ref()
        .map(|dir| dir.to_string_lossy().into_owned());
    let mut new_agent = Agent::new_with_parent_and_initial_working_dir(
        Arc::clone(&provider),
        registry,
        working_dir_string.as_deref(),
        report_back_to_session_id.clone(),
    );
    if let Some(pins) = &account_pins {
        new_agent.inherit_account_pins(pins)?;
    }
    new_agent.set_memory_enabled(memory_enabled);
    // Inline swarm mode renders a live gallery of worker viewports in the
    // coordinator TUI; enable the per-agent output tap so this worker streams a
    // throttled output tail onto the bus.
    if matches!(
        crate::config::config().agents.swarm_spawn_mode,
        crate::config::SwarmSpawnMode::Inline
    ) {
        new_agent.set_inline_output_tap(true);
    }
    if selection.provider_key.is_some() {
        new_agent.set_session_provider_key(selection.provider_key.clone());
    }
    let client_session_id = new_agent.session_id().to_string();

    if let Some(model) = selection.model {
        // Build a model-switch request that preserves the coordinator's auth
        // route (e.g. claude-api vs claude-oauth, or an openai-compatible
        // profile) so the spawned headless agent reconstructs the exact
        // provider/auth the coordinator was using instead of a config default.
        let model_request = model_request
            .ok_or_else(|| anyhow::anyhow!("Model override is missing its switch request"))?;
        // A worker that silently runs a model other than the requested one burns
        // the wrong quota and produces results the caller attributes to the wrong
        // model, with only a log line to explain it (#512, #514, #519). So check
        // the *outcome*, not whether `set_model` returned Ok: a provider that
        // cannot switch is fine as long as it already serves the requested model,
        // and a switch that "succeeds" onto a different model is not.
        let automatic_source = selection
            .route_api_method
            .as_deref()
            .filter(|_| selection.allow_account_failover && !model.contains([':', '@']));
        let mut switch_error = match captured {
            Some(captured) => super::provider_control::captured_routes::apply_model(
                &mut new_agent,
                &model_request,
                Some(captured),
            ),
            None => new_agent.set_inherited_model(&model_request, automatic_source),
        }
        .err();
        if protected_account && let Some(error) = &switch_error {
            anyhow::bail!("Cannot spawn session on its saved account: {error:#}");
        }
        // The inherited route can name a credential this process no longer
        // has (the coordinator's session predates a credential-type change).
        // Keep the requested model on the credential that does exist instead
        // of refusing the spawn; the outcome check below still guards the model.
        if let Some(error) = switch_error.as_ref()
            && let Some((fallback, _)) =
                crate::provider::stale_credential_route_fallback(&model_request)
        {
            crate::logging::warn(&format!(
                "Headless session route '{model_request}' is not usable ({error}); retrying via '{fallback}'"
            ));
            if new_agent.set_model(&fallback).is_ok() {
                switch_error = None;
            }
        }
        if let Some(error) = switch_error.as_ref() {
            crate::logging::warn(&format!(
                "Failed to set headless session model override '{model}' (request '{model_request}'): {error}"
            ));
        }
        let resolved = new_agent.provider_model();
        if !models_are_equivalent(&resolved, &model) {
            let detail = switch_error
                .map(|error| format!(": {error}"))
                .unwrap_or_else(|| " (the switch reported success)".to_string());
            anyhow::bail!(
                "Cannot spawn session on model '{model}' (request '{model_request}'){detail}. \
                 It would run '{resolved}' instead; refusing to silently use a different \
                 model. Check the model id and that its provider is authenticated."
            );
        }
    }

    if let Some(effort) = effort_override
        .as_deref()
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
        && let Err(e) = new_agent.set_reasoning_effort(effort)
    {
        crate::logging::warn(&format!(
            "Failed to set headless session reasoning effort override '{}': {}",
            effort, e
        ));
    }

    new_agent.set_debug(true);

    if let Some(parent_id) = report_back_to_session_id.as_deref() {
        crate::session_env::inherit_session_env(parent_id, &client_session_id);
    }

    if selfdev_requested {
        new_agent.set_canary("self-dev");
    }

    {
        let mut current = global_session_id.write().await;
        if current.is_empty() {
            *current = client_session_id.clone();
        }
    }

    let (swarm_id, friendly_name) = register_headless_session(
        sessions,
        swarm_members,
        swarms_by_id,
        soft_interrupt_queues,
        new_agent,
        working_dir.clone(),
        report_back_to_session_id,
    )
    .await?;
    Ok(serde_json::json!({
        "session_id": client_session_id,
        "working_dir": working_dir,
        "swarm_id": swarm_id,
        "friendly_name": friendly_name,
        "is_canary": selfdev_requested,
    })
    .to_string())
}

/// Publish a ready agent without attaching a window, taking focus, or
/// starting a turn. Only spawned workers report back to another session.
pub(super) async fn register_headless_session(
    sessions: &SessionAgents,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    soft_interrupt_queues: &SessionInterruptQueues,
    new_agent: Agent,
    working_dir: Option<std::path::PathBuf>,
    report_back_to_session_id: Option<String>,
) -> Result<(Option<String>, String)> {
    let client_session_id = new_agent.session_id().to_owned();
    let swarm_enabled = crate::config::config().features.swarm;
    let agent = Arc::new(Mutex::new(new_agent));
    sessions
        .register_new(client_session_id.clone(), Arc::clone(&agent))
        .await?;
    let (provider_model, provider_name, auth_method, effort) = {
        let agent_guard = agent.lock().await;
        register_session_interrupt_queue(
            soft_interrupt_queues,
            &client_session_id,
            agent_guard.soft_interrupt_queue(),
        )
        .await;
        register_background_tool_signal(&client_session_id, agent_guard.background_tool_signal());
        let route_api_method = agent_guard.session_route_api_method();
        let auth_method = agent_guard
            .active_resolved_credential()
            .map(|credential| credential.auth_method_label().to_string())
            .or_else(|| {
                route_api_method.as_deref().and_then(|route| {
                    let route = route.to_ascii_lowercase();
                    if route.contains("oauth") {
                        Some("OAuth".to_string())
                    } else if route.contains("api") || route.contains("compatible") {
                        Some("API key".to_string())
                    } else {
                        None
                    }
                })
            });
        (
            agent_guard.provider_model(),
            agent_guard.provider_name(),
            auth_method,
            crate::session_effort::session_effort(&client_session_id),
        )
    };

    let swarm_id = if swarm_enabled {
        // A spawned worker belongs to its parent's swarm. A standalone
        // headless session is an independent root and gets its own swarm.
        let parent_swarm_id = if let Some(parent_id) = report_back_to_session_id.as_deref() {
            let members = swarm_members.read().await;
            members
                .get(parent_id)
                .and_then(|member| member.swarm_id.clone())
        } else {
            None
        };
        parent_swarm_id.or_else(|| swarm_id_for_session(&client_session_id))
    } else {
        None
    };
    let friendly_name = crate::id::extract_session_name(&client_session_id)
        .map(|s| s.to_string())
        .unwrap_or_else(|| client_session_id[..8.min(client_session_id.len())].to_string());

    {
        let now = Instant::now();
        let mut members = swarm_members.write().await;
        members.insert(
            client_session_id.clone(),
            SwarmMember {
                session_id: client_session_id.clone(),
                event_tx: sessions.headless_event_sink(),
                event_txs: HashMap::new(),
                working_dir,
                swarm_id: swarm_id.clone(),
                swarm_enabled,
                status: "ready".to_string(),
                detail: None,
                task_label: None,
                friendly_name: Some(friendly_name.clone()),
                report_back_to_session_id: report_back_to_session_id.clone(),
                latest_completion_report: None,
                role: "agent".to_string(),
                joined_at: now,
                last_status_change: now,
                is_headless: true,
                output_tail: None,
                todo_progress: None,
                todo_items: Vec::new(),
                runtime: crate::protocol::SwarmMemberRuntime {
                    model: Some(provider_model),
                    provider: Some(provider_name),
                    auth_method,
                    effort,
                    elapsed_secs: Some(0),
                    activity_age_secs: None,
                    ..Default::default()
                },
            },
        );
    }

    if let Some(ref id) = swarm_id {
        let mut swarms = swarms_by_id.write().await;
        swarms
            .entry(id.clone())
            .or_insert_with(HashSet::new)
            .insert(client_session_id.clone());
    }

    // Headless sessions never auto-claim coordinator; only TUI-connected sessions do.
    if let Some(ref id) = swarm_id {
        broadcast_swarm_status(id, swarm_members, swarms_by_id).await;
    }

    crate::runtime_memory_log::emit_event(
        crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
            "session_created",
            "headless_session_created",
        )
        .with_session_id(client_session_id.clone())
        .with_detail(
            swarm_id
                .as_deref()
                .map(|id| format!("headless swarm={id}"))
                .unwrap_or_else(|| "headless swarm=<none>".to_string()),
        ),
    );

    Ok((swarm_id, friendly_name))
}

/// Whether a resolved provider model satisfies a requested model id.
///
/// Routes legitimately canonicalize ids (dated aliases, `[1m]`/`[web]` suffixes,
/// and vendor prefixes like `anthropic/`), so compare on a normalized form and
/// allow either side to be a prefix of the other. This exists only to decide
/// whether to log a mismatch, so it errs toward staying quiet.
fn models_are_equivalent(resolved: &str, requested: &str) -> bool {
    fn normalize(model: &str) -> String {
        let model = model.trim().to_ascii_lowercase();
        let bare = model.rsplit('/').next().unwrap_or(&model);
        let bare = bare.split(':').next_back().unwrap_or(bare);
        bare.split('[').next().unwrap_or(bare).trim().to_string()
    }
    let resolved = normalize(resolved);
    let requested = normalize(requested);
    if resolved.is_empty() || requested.is_empty() {
        return true;
    }
    resolved.starts_with(&requested) || requested.starts_with(&resolved)
}

#[cfg(test)]
mod tests {
    use super::models_are_equivalent;

    #[test]
    fn equivalent_models_tolerate_route_canonicalization() {
        // Routes legitimately rewrite ids; these must not look like mismatches.
        assert!(models_are_equivalent(
            "claude-sonnet-4-6",
            "claude-sonnet-4-6"
        ));
        assert!(models_are_equivalent(
            "claude-sonnet-4-5-20250929",
            "claude-sonnet-4-5"
        ));
        assert!(models_are_equivalent(
            "anthropic/claude-sonnet-4-6",
            "claude-sonnet-4-6"
        ));
        assert!(models_are_equivalent(
            "claude-opus-4-6",
            "claude-opus-4-6[1m]"
        ));
        assert!(models_are_equivalent(
            "gpt-5.6-pro",
            "openai-api:gpt-5.6-pro"
        ));
        // Unknown/empty resolution should stay quiet rather than cry wolf.
        assert!(models_are_equivalent("", "claude-sonnet-4-6"));
    }

    #[test]
    fn different_models_are_reported_as_mismatched() {
        // The #519 symptom: a worker asked for one model and got the
        // coordinator's instead.
        assert!(!models_are_equivalent(
            "deepseek-v4-pro",
            "deepseek-v4-flash"
        ));
        assert!(!models_are_equivalent("deepseek-v4-pro", "MiniMax-M3"));
        assert!(!models_are_equivalent(
            "claude-fable-5",
            "deepseek-v4-flash"
        ));
        assert!(!models_are_equivalent("gpt-5.6-sol", "gpt-5.5"));
    }
}
