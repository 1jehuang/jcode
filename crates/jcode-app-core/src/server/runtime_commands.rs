//! Runtime-backed slash command execution. No command becomes an agent prompt.
use crate::agent::Agent;
use anyhow::{Result, bail};
use jcode_harness_api::RuntimeCommand;
use serde_json::{Value, json};

pub(super) fn boolean_action(
    args: &[String],
    current: bool,
    toggle_empty: bool,
) -> Result<Option<bool>> {
    match args {
        [] if toggle_empty => Ok(Some(!current)),
        [] => Ok(None),
        [arg] => match arg.to_ascii_lowercase().as_str() {
            "status" | "show" => Ok(None),
            "on" | "enable" | "enabled" => Ok(Some(true)),
            "off" | "disable" | "disabled" => Ok(Some(false)),
            "toggle" => Ok(Some(!current)),
            _ => bail!("Expected on, off, toggle, or status"),
        },
        _ => bail!("Expected at most one argument"),
    }
}

/// Stop one of this session's background tasks, as `bg cancel` does.
pub(super) async fn background_cancel(
    session_id: &str,
    args: &[String],
) -> Result<(Value, String)> {
    let [task_id] = args else {
        bail!("Usage: background_cancel <task_id>");
    };
    let manager = crate::background::global();
    let plain_id = std::path::Path::new(task_id)
        .file_name()
        .and_then(|name| name.to_str())
        == Some(task_id.as_str());
    // Read the status file raw: status() can settle a finished detached task
    // and publish its completion, which must not happen for another session.
    let owner = if plain_id {
        tokio::fs::read(manager.status_path_for(task_id)).await.ok()
    } else {
        None
    }
    .and_then(|bytes| serde_json::from_slice::<crate::background::TaskStatusFile>(&bytes).ok());
    if owner.is_none_or(|status| status.session_id != session_id) {
        bail!("No background task {task_id} in this session");
    }
    let cancelled = manager.cancel(task_id).await?;
    let message = if cancelled {
        format!("Stopped background task {task_id}")
    } else {
        format!("Background task {task_id} is not running")
    };
    Ok((json!({"task_id": task_id, "cancelled": cancelled}), message))
}

fn status_only(args: &[String]) -> Result<()> {
    match args {
        [] => Ok(()),
        [arg] if matches!(arg.as_str(), "status" | "show" | "stats") => Ok(()),
        _ => bail!("This command accepts only status, show, or stats"),
    }
}

pub(super) async fn execute(
    agent: &mut Agent,
    command: RuntimeCommand,
    args: &[String],
    swarm_enabled: bool,
    swarm_data: Value,
) -> Result<(Value, String)> {
    let config = crate::config::Config::load();
    let data = match command {
        RuntimeCommand::Agent => return agent_profile(agent, args),
        RuntimeCommand::Review | RuntimeCommand::Judge | RuntimeCommand::Subagent => {
            let role = match command {
                RuntimeCommand::Review => "review",
                RuntimeCommand::Judge => "judge",
                _ => "swarm",
            };
            let (explicit_model, label, requested) = role_args(args, role)?;
            let prompt = match command {
                RuntimeCommand::Review => format!(
                    "Independently review the current working tree changes. Inspect the diff, correctness, regressions, security and tests. Report concrete findings with file references. Do not edit files. User focus: {requested}"
                ),
                RuntimeCommand::Judge => format!(
                    "Independently judge the current implementation against the user request. Inspect actual changes and verification evidence, identify unmet acceptance criteria and missing tests. Do not edit files. User focus: {requested}"
                ),
                _ if requested.trim().is_empty() => bail!("Usage: /subagent <task>"),
                _ => requested,
            };
            let global = match command {
                RuntimeCommand::Review => config.autoreview.model.clone(),
                RuntimeCommand::Judge => config.autojudge.model.clone(),
                _ => agent.subagent_model().or(config.agents.swarm_model.clone()),
            };
            let model = explicit_model.or_else(|| {
                agent
                    .session_for_split()
                    .effective_agent_model(role, global)
            });
            let output = agent
                .registry()
                .execute(
                    "swarm",
                    json!({"action": "spawn", "label": label, "prompt": prompt, "model": model}),
                    crate::tool::ToolContext {
                        session_id: agent.session_id().into(),
                        message_id: crate::id::new_id("msg"),
                        tool_call_id: crate::id::new_id("call"),
                        working_dir: agent.working_dir().map(std::path::PathBuf::from),
                        stdin_request_tx: None,
                        graceful_shutdown_signal: None,
                        execution_mode: crate::tool::ToolExecutionMode::Direct,
                    },
                )
                .await?;
            let metadata = output
                .metadata
                .ok_or_else(|| anyhow::anyhow!("Spawn returned no structured session metadata"))?;
            return Ok((
                json!({"spawned_session_id": metadata["session_id"], "role": role, "model": model}),
                output.output,
            ));
        }
        RuntimeCommand::ProviderTestCoverage => {
            let report = if args.is_empty() {
                let (coverage, path) = crate::live_tests::load_coverage(None)?;
                let summary = crate::live_tests::strict_live_provider_model_coverage_summary(
                    &coverage,
                    path.display().to_string(),
                );
                crate::live_tests::format_strict_live_provider_model_coverage_summary(&summary, 0)
            } else {
                let model = if args.len() > 1 {
                    args[1..].join(" ")
                } else {
                    agent.provider_model()
                };
                crate::live_tests::format_provider_test_coverage_report(&args[0], &model, None)
            };
            return Ok((
                json!({"report": report, "source": "persisted_verification"}),
                report,
            ));
        }
        RuntimeCommand::RefreshModelList
        | RuntimeCommand::Continue
        | RuntimeCommand::ResumeAll
        | RuntimeCommand::ServerReload => {
            bail!("Command must be routed through the server control handler")
        }
        RuntimeCommand::Skills => {
            status_only(args)?;
            agent.registry().skills().write().await.reload_global()?;
            let data = agent.runtime_skills_snapshot();
            return Ok((data.clone(), skills_report(&data)));
        }
        RuntimeCommand::Mcp => {
            let session_id = agent.session_id().to_string();
            let working_dir = agent.working_dir().map(std::path::PathBuf::from);
            return mcp(&agent.registry(), &session_id, working_dir.as_deref(), args).await;
        }
        RuntimeCommand::Context => {
            status_only(args)?;
            agent.runtime_context_snapshot().await
        }
        RuntimeCommand::Info => {
            status_only(args)?;
            json!({"session_id": agent.session_id(), "working_dir": agent.working_dir(),
                "provider": agent.provider_name(), "model": agent.provider_model(),
                "reasoning_effort": agent.provider_reasoning_effort(),
                "context_window": agent.provider_context_window(),
                "last_usage": agent.last_usage(), "token_usage_totals": agent.token_usage_totals(),
                "memory_enabled": agent.memory_enabled(), "swarm_enabled": swarm_enabled,
                "autoreview_enabled": agent.autoreview_enabled().unwrap_or(config.autoreview.enabled),
                "autojudge_enabled": agent.autojudge_enabled().unwrap_or(config.autojudge.enabled),
                "subagent_model": agent.subagent_model(), "transport": agent.provider_handle().transport(),
                "service_tier": agent.provider_handle().service_tier()})
        }
        RuntimeCommand::Cache => {
            match args {
                [] => {}
                [arg] if matches!(arg.as_str(), "stats" | "status" | "show") => {}
                [arg] if matches!(arg.as_str(), "extend" | "1h" | "5m") => {
                    crate::config::Config::set_anthropic_cache_ttl_1h(arg != "5m")?;
                }
                _ => bail!(
                    "Usage: /cache [stats|status|extend|1h|5m]. Cache eviction/prewarming is not available through this runtime API."
                ),
            }
            json!({"anthropic_cache_ttl": if crate::provider::anthropic::is_cache_ttl_1h() { "1h" } else { "5m" },
                "setting_scope": "Anthropic, subsequent requests only", "provider": agent.provider_name(),
                "last_usage": agent.last_usage(), "token_usage_totals": agent.token_usage_totals(),
                "expiry": null, "expiry_available": false})
        }
        RuntimeCommand::Memory => {
            if args == ["extract"] {
                if !agent.memory_enabled() {
                    bail!("Memory is disabled for this session");
                }
                let transcript = agent.build_transcript_for_extraction();
                if transcript.len() < 200 {
                    bail!("Not enough transcript for memory extraction");
                }
                crate::memory_agent::trigger_final_extraction_with_dir(
                    transcript,
                    agent.session_id().into(),
                    agent.working_dir().map(str::to_string),
                );
                return Ok((
                    json!({"scheduled": true}),
                    "Memory extraction scheduled, not yet completed.".into(),
                ));
            }
            if let Some(enabled) = boolean_action(args, agent.memory_enabled(), true)? {
                agent.set_memory_enabled(enabled);
                if !enabled {
                    crate::memory::clear_pending_memory(agent.session_id());
                }
            }
            json!({"enabled": agent.memory_enabled(), "activity": agent.debug_memory_profile(), "pipeline_active": crate::memory_agent::is_active()})
        }
        RuntimeCommand::Swarm => {
            status_only(args)?;
            json!({"enabled": swarm_enabled, "default_enabled": config.features.swarm, "members": swarm_data})
        }
        RuntimeCommand::Agents => {
            let (global, args) = match args.split_first() {
                Some((scope, rest)) if matches!(scope.as_str(), "global" | "default") => {
                    (true, rest)
                }
                _ => (false, args),
            };
            match args {
                [] => {}
                [arg]
                    if matches!(
                        arg.as_str(),
                        "show" | "status" | "swarm" | "review" | "judge" | "memory" | "ambient"
                    ) => {}
                [target, model] => {
                    let model = if model == "default" {
                        None
                    } else {
                        Some(model.clone())
                    };
                    if global {
                        crate::config::Config::set_agent_model_default(target, model.as_deref())?;
                    } else {
                        agent.set_agent_model_override(target, model)?;
                    }
                }
                _ => bail!(
                    "Usage: /agents [global] [swarm|review|judge|memory|ambient] [model|inherit]."
                ),
            }
            let config = crate::config::Config::load();
            json!({"scope": if global { "global" } else { "session" }, "defaults": {"swarm": config.agents.swarm_model, "memory": config.agents.memory_model, "review": config.autoreview.model, "judge": config.autojudge.model, "ambient": config.ambient.model}, "overrides": agent.runtime_agent_model_overrides(), "models": agent.available_models_for_switching()})
        }
        RuntimeCommand::SubagentModel => {
            match args {
                [] => {}
                [arg] if matches!(arg.as_str(), "status" | "show") => {}
                [model] => agent.set_subagent_model(if model == "default" {
                    None
                } else {
                    Some(model.clone())
                })?,
                _ => bail!("Usage: /subagent-model [show|inherit|model]"),
            }
            json!({"model": agent.subagent_model(), "configured_default": config.agents.swarm_model, "inherit_model": agent.provider_model()})
        }
        RuntimeCommand::Autoreview => {
            let current = agent
                .autoreview_enabled()
                .unwrap_or(config.autoreview.enabled);
            if let Some(enabled) = boolean_action(args, current, false)? {
                agent.set_autoreview_enabled(enabled)?;
            }
            json!({"enabled": agent.autoreview_enabled().unwrap_or(config.autoreview.enabled), "default_enabled": config.autoreview.enabled})
        }
        RuntimeCommand::Autojudge => {
            let current = agent
                .autojudge_enabled()
                .unwrap_or(config.autojudge.enabled);
            if let Some(enabled) = boolean_action(args, current, false)? {
                agent.set_autojudge_enabled(enabled)?;
            }
            json!({"enabled": agent.autojudge_enabled().unwrap_or(config.autojudge.enabled), "default_enabled": config.autojudge.enabled})
        }
        RuntimeCommand::Transport => {
            let provider = agent.provider_handle();
            match args {
                [] => {}
                [arg] if matches!(arg.as_str(), "status" | "show") => {}
                [transport] if matches!(transport.as_str(), "auto" | "https" | "websocket") => {
                    provider.set_transport(transport)?
                }
                _ => bail!("Usage: /transport [status|auto|https|websocket]"),
            }
            json!({"transport": provider.transport(), "provider": provider.display_name()})
        }
        RuntimeCommand::Fast => {
            let provider = agent.provider_handle();
            let current = provider.service_tier();
            let action = match args {
                [] => Some(if current.as_deref() == Some("priority") {
                    "off"
                } else {
                    "priority"
                }),
                [arg] if matches!(arg.as_str(), "status" | "show") => None,
                [arg] if matches!(arg.as_str(), "on" | "fast" | "priority") => Some("priority"),
                [arg] if matches!(arg.as_str(), "ultra" | "ultrafast" | "ultra-fast") => {
                    Some("ultrafast")
                }
                [arg] if matches!(arg.as_str(), "off" | "flex" | "auto") => Some(arg.as_str()),
                _ => bail!("Usage: /fast [on|ultra|off|priority|flex|auto|status]"),
            };
            if let Some(tier) = action {
                provider.set_service_tier(tier)?;
            }
            json!({"service_tier": provider.service_tier(), "provider": provider.display_name()})
        }
        RuntimeCommand::Telemetry => {
            use crate::telemetry::TelemetryCategory;
            let usage = "Usage: /telemetry [all|none] or /telemetry <content|usage|crashes|features|cost|accounts> on|off";
            let parse_on = |v: &str| match v {
                "on" | "yes" | "true" | "1" => Some(true),
                "off" | "no" | "false" | "0" => Some(false),
                _ => None,
            };
            let mut checked = crate::telemetry::category_settings();
            let changed = match args {
                [] => false,
                [arg] if matches!(arg.as_str(), "show" | "status") => false,
                [arg] if matches!(arg.as_str(), "everything" | "all" | "on") => {
                    checked = [true; 6];
                    true
                }
                [arg] if matches!(arg.as_str(), "nothing" | "none" | "off") => {
                    checked = [false; 6];
                    true
                }
                [key, value] => {
                    let (Some(category), Some(on)) =
                        (TelemetryCategory::from_key(key), parse_on(value))
                    else {
                        bail!("{usage}");
                    };
                    if let Some(i) = TelemetryCategory::ALL.iter().position(|c| *c == category) {
                        checked[i] = on;
                    }
                    true
                }
                _ => bail!("{usage}"),
            };
            if changed {
                if checked.iter().any(|on| *on) && crate::telemetry::opt_out_forced_by_env() {
                    bail!("Telemetry is forced off by the runtime environment");
                }
                crate::telemetry::set_category_settings(checked);
            }
            let status = crate::telemetry::status();
            let categories: serde_json::Map<String, serde_json::Value> = TelemetryCategory::ALL
                .into_iter()
                .map(|c| (c.key().to_string(), json!(c.enabled())))
                .collect();
            json!({"enabled": status.enabled, "content_sharing_enabled": status.content_sharing_enabled, "categories": categories, "opt_out_source": status.opt_out_source.map(|source| source.as_str())})
        }
        RuntimeCommand::Subscription => {
            status_only(args)?;
            let configured = crate::subscription_catalog::has_credentials();
            if configured {
                let me = crate::subscription_api::fetch_subscription_me().await?;
                json!({"configured": true, "source": "live", "account": me})
            } else {
                json!({"configured": false, "source": "local", "cached_tier": crate::subscription_catalog::cached_tier().map(|tier| tier.as_str()), "message": "Log in to Jcode to fetch live hosted usage and spending limit."})
            }
        }
        RuntimeCommand::Overnight
        | RuntimeCommand::Productivity
        | RuntimeCommand::Initiatives
        | RuntimeCommand::Premium
        | RuntimeCommand::Remote
        | RuntimeCommand::Auth
        | RuntimeCommand::Logout => {
            return super::runtime_special_commands::execute(agent, command, args).await;
        }
    };
    let message = serde_json::to_string_pretty(&data)?;
    Ok((data, message))
}

/// Profile files are read only by the runtime, relative to the session cwd.
/// Load and validate before replacing the persisted instruction snapshot.
fn agent_profile(agent: &mut Agent, args: &[String]) -> Result<(Value, String)> {
    let working_dir = agent.working_dir().map(std::path::PathBuf::from);
    let profile_dir = || {
        working_dir.as_deref().ok_or_else(|| {
            anyhow::anyhow!("This session has no working directory; cannot resolve agent profiles.")
        })
    };
    let current = agent
        .session_for_split()
        .agent_profile
        .as_ref()
        .map(|profile| profile.name.clone());
    let changed = !args.is_empty();
    let mut ignored_fields = Vec::new();
    let mut load_profile = |name: &str| -> Result<crate::agent_profile::AgentProfile> {
        let (profile, fields) = crate::agent_profile::load_with_metadata(name, profile_dir()?)?;
        ignored_fields = fields;
        Ok(profile)
    };
    let current_profile = agent.session_for_split().agent_profile.clone();
    let system_prompt = agent.session_for_split().system_prompt.as_deref();
    let profile = match args {
        [] => None,
        [action] if action == "off" => Some(None),
        [action] if action == "reload" => {
            let name = current.as_deref().ok_or_else(|| {
                anyhow::anyhow!("No agent profile is selected. Use /agent NAME first.")
            })?;
            let mut profile = load_profile(name)?;
            profile.instruction_sources = current_profile
                .as_ref()
                .unwrap()
                .instruction_sources
                .clone();
            Some(Some(profile))
        }
        [action, name, encoded] if action == "--select" => {
            let mut profile = load_profile(name)?;
            profile.instruction_sources = crate::instruction_sources::select(
                working_dir.as_deref(),
                system_prompt,
                &[],
                encoded,
            )?;
            Some(Some(profile))
        }
        [action, rest @ ..] if action == "--sources" => {
            let (expected, encoded) = match rest {
                [encoded] => (None, encoded),
                [expected, encoded] => (Some(expected), encoded),
                _ => bail!("Usage: /agent --sources [EXPECTED_PROFILE_NAME] JSON_SOURCE_IDS"),
            };
            let mut profile = current_profile.clone().ok_or_else(|| {
                anyhow::anyhow!("No agent profile is selected. Use /agent NAME first.")
            })?;
            if let Some(expected) = expected
                && expected != &profile.name
            {
                bail!(
                    "Agent profile changed from {expected:?} to {:?}. Reopen profile options before applying this draft.",
                    profile.name
                );
            }
            profile.instruction_sources = crate::instruction_sources::select(
                working_dir.as_deref(),
                system_prompt,
                &profile.instruction_sources,
                encoded,
            )?;
            Some(Some(profile))
        }
        [name] => Some(Some(load_profile(name)?)),
        _ => bail!(
            "Usage: /agent [NAME|off|reload], --select NAME JSON_SOURCE_IDS, or --sources JSON_SOURCE_IDS"
        ),
    };
    if let Some(profile) = profile {
        agent.set_agent_profile(profile)?;
    }
    // Discovery failures must not prevent clearing a selected snapshot or turn
    // a successfully persisted selection into a reported failure.
    let available = if changed {
        working_dir
            .as_deref()
            .and_then(|dir| crate::agent_profile::list(dir).ok())
            .unwrap_or_default()
    } else {
        crate::agent_profile::list(profile_dir()?)?
    };
    let current = agent
        .session_for_split()
        .agent_profile
        .as_ref()
        .map(|profile| profile.name.clone());
    let message = if changed {
        match current.as_deref() {
            Some(name) => format!(
                "{} Other Jcode-loaded instruction files are excluded unless selected in profile options. /agent reload refreshes the profile body and keeps extra source snapshots; reapply source options to refresh those. Stored session instructions are additive only when selected.",
                crate::agent_profile::application_notice(name, &ignored_fields)
            ),
            None => {
                "Agent profile off. Base instructions remain unchanged; applies on the next turn."
                    .into()
            }
        }
    } else {
        let names = if available.is_empty() {
            "(none)".into()
        } else {
            available.join(", ")
        };
        format!(
            "Current agent profile: {}\nAvailable profiles: {names}\nUse /agent NAME, /agent reload, or /agent off. Project .jcode/agents/NAME.md overrides ~/.jcode/agents/NAME.md.",
            current.as_deref().unwrap_or("off")
        )
    };
    let sources = agent
        .session_for_split()
        .agent_profile
        .as_ref()
        .map(|profile| profile.instruction_sources.as_slice())
        .unwrap_or_default();
    let instruction_sources = crate::instruction_sources::choices(
        working_dir.as_deref(),
        agent.session_for_split().system_prompt.as_deref(),
        sources,
    );
    let included_sources: Vec<_> = sources.iter().map(|source| source.id.as_str()).collect();
    let native_instruction_files_managed_by_provider =
        agent.provider_handle().uses_own_system_prompt();
    let notice = if native_instruction_files_managed_by_provider {
        "This controls Jcode-loaded instructions only. The provider still loads and manages its own native instruction files."
    } else {
        "This controls Jcode-loaded instructions. Selected extras are snapshots; reapply source options to refresh them."
    };
    Ok((
        json!({"current": current, "available": available, "changed": changed, "effective": "next_turn",
        "included_sources": included_sources, "instruction_sources": instruction_sources,
        "instruction_scope": "jcode", "native_instruction_files_managed_by_provider": native_instruction_files_managed_by_provider,
        "instruction_source_notice": notice}),
        format!("{message}\n{notice}"),
    ))
}

/// `/mcp [reconnect|enable|disable|approve|approve-all|reject <server>]`:
/// server state for the TUI dialog, plus Claude Code's per-server actions.
/// Needs no agent lock, so it also works mid-turn. Enable/disable persist via
/// [`crate::mcp::McpConfig::set_enabled_override`]; approve/reject answer the
/// project-server prompt via [`crate::mcp::McpConfig::set_project_approval`].
pub(super) async fn mcp(
    registry: &crate::tool::Registry,
    session_id: &str,
    working_dir: Option<&std::path::Path>,
    args: &[String],
) -> Result<(Value, String)> {
    // UI actions, not tool calls: no tool hooks or telemetry.
    let run = |action: &str, server: Option<&str>| {
        registry.execute_mcp_management(
            match (action, server) {
                ("inspect", None) => crate::tool::policy::McpManagementAction::Inspect,
                ("connect", Some(server)) => {
                    crate::tool::policy::McpManagementAction::Connect(server.into())
                }
                ("disconnect", Some(server)) => {
                    crate::tool::policy::McpManagementAction::Disconnect(server.into())
                }
                _ => unreachable!("host MCP route uses only typed inspection/connect/disconnect"),
            },
            crate::tool::ToolContext {
                session_id: session_id.into(),
                message_id: crate::id::new_id("msg"),
                tool_call_id: crate::id::new_id("call"),
                working_dir: None,
                stdin_request_tx: None,
                graceful_shutdown_signal: None,
                execution_mode: crate::tool::ToolExecutionMode::Direct,
            },
        )
    };
    let inspect = || async {
        let mut data = run("inspect", None)
            .await?
            .metadata
            .ok_or_else(|| anyhow::anyhow!("MCP inspect returned no data"))?;
        // A disable/enable from `/mcp` applies before the next config reload.
        let overrides = crate::mcp::McpConfig::enabled_overrides();
        for server in data["servers"].as_array_mut().into_iter().flatten() {
            // Project servers already report their fresh approval state.
            if server["source"]
                .as_str()
                .is_some_and(crate::mcp::is_project_mcp_source)
            {
                continue;
            }
            let Some(&enabled) = server["name"].as_str().and_then(|n| overrides.get(n)) else {
                continue;
            };
            server["enabled"] = json!(enabled);
            if !enabled && server["status"] != "connected" {
                server["status"] = json!("disabled");
            } else if enabled && server["status"] == "disabled" {
                server["status"] = json!("not connected");
            }
        }
        anyhow::Ok(data)
    };
    let status_of = |data: &Value, name: &str| {
        data["servers"]
            .as_array()
            .and_then(|servers| servers.iter().find(|s| s["name"] == name))
            .map(|s| {
                (
                    s["status"].as_str().unwrap_or("").to_string(),
                    s["error"].as_str().map(str::to_string),
                )
            })
    };

    let (action, server) = match args {
        [] => return Ok((inspect().await?, String::new())),
        [action, server]
            if matches!(
                action.as_str(),
                "reconnect"
                    | "enable"
                    | "disable"
                    | "approve"
                    | "approve-all"
                    | "reject"
                    | "authenticate"
                    | "clear-auth"
            ) =>
        {
            (action.as_str(), server.as_str())
        }
        _ => bail!(
            "Usage: /mcp [reconnect|enable|disable|authenticate|clear-auth|approve|approve-all|reject <server>]"
        ),
    };
    if status_of(&inspect().await?, server).is_none() {
        bail!("MCP server \"{server}\" not found");
    }
    if matches!(action, "authenticate" | "clear-auth") {
        return mcp_auth(action, server, working_dir, &run, inspect, status_of).await;
    }
    // For a server from a project config file, enabling or disabling it is
    // answering the approval prompt, as in Claude Code.
    let from_project = inspect().await?["servers"]
        .as_array()
        .and_then(|servers| servers.iter().find(|s| s["name"] == server))
        .and_then(|s| s["source"].as_str())
        .is_some_and(crate::mcp::is_project_mcp_source);
    let approval = match action {
        "approve" => Some(crate::mcp::McpApproval::Approve),
        "approve-all" => Some(crate::mcp::McpApproval::ApproveAll),
        "reject" => Some(crate::mcp::McpApproval::Reject),
        "enable" if from_project => Some(crate::mcp::McpApproval::Approve),
        "disable" if from_project => Some(crate::mcp::McpApproval::Reject),
        _ => None,
    };
    if let Some(approval) = approval {
        let project = working_dir.ok_or_else(|| {
            anyhow::anyhow!(
                "No project directory for this session right now; retry after the current turn"
            )
        })?;
        // "All future servers" also covers the ones still waiting now.
        let waiting: Vec<String> = if approval == crate::mcp::McpApproval::ApproveAll {
            inspect().await?["servers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|s| s["status"] == "needs approval" && s["name"] != server)
                .filter_map(|s| s["name"].as_str().map(str::to_string))
                .collect()
        } else {
            Vec::new()
        };
        crate::mcp::McpConfig::set_project_approval(project, server, approval)?;
        for other in &waiting {
            run("connect", Some(other)).await.ok();
        }
        if approval == crate::mcp::McpApproval::Reject {
            run("disconnect", Some(server)).await.ok();
            let message = if action == "disable" {
                format!("MCP server \"{server}\" disabled")
            } else {
                format!("Continuing without MCP server \"{server}\"")
            };
            return Ok((inspect().await?, message));
        }
        run("connect", Some(server)).await?;
        let data = inspect().await?;
        let message = match status_of(&data, server) {
            Some((status, _)) if status == "connected" && action == "enable" => {
                format!("MCP server \"{server}\" enabled")
            }
            Some((status, _)) if status == "connected" => {
                format!("MCP server \"{server}\" approved and connected")
            }
            Some((_, Some(error))) => {
                format!("MCP server \"{server}\" approved, but failed to connect: {error}")
            }
            _ => format!("MCP server \"{server}\" approved"),
        };
        return Ok((data, message));
    }
    if action != "reconnect" {
        crate::mcp::McpConfig::set_enabled_override(server, action == "enable")?;
    }
    if action != "enable" {
        run("disconnect", Some(server)).await?;
    }
    if action != "disable" {
        run("connect", Some(server)).await?;
    }
    let data = inspect().await?;
    // Claude Code's wording (its `iwt` reconnect results).
    let message = match (action, status_of(&data, server)) {
        ("disable", _) => format!("MCP server \"{server}\" disabled"),
        (_, Some((status, _))) if status == "connected" => match action {
            "enable" => format!("MCP server \"{server}\" enabled"),
            _ => format!("Reconnected to {server}."),
        },
        (_, Some((status, _))) if status == "needs authentication" => {
            format!("{server} requires authentication. Use the 'Authenticate' option.")
        }
        (_, Some((_, Some(error)))) => format!("Failed to reconnect to {server}: {error}"),
        _ => format!("Failed to reconnect to {server}."),
    };
    Ok((data, message))
}

/// `authenticate` runs jcode's MCP OAuth login (it opens the browser), then
/// reconnects; `clear-auth` forgets the stored tokens and disconnects.
async fn mcp_auth<Run, RunFut, Inspect, InspectFut, StatusOf>(
    action: &str,
    server: &str,
    working_dir: Option<&std::path::Path>,
    run: &Run,
    inspect: Inspect,
    status_of: StatusOf,
) -> Result<(Value, String)>
where
    Run: Fn(&str, Option<&str>) -> RunFut,
    RunFut: std::future::Future<Output = Result<crate::tool::ToolOutput>>,
    Inspect: Fn() -> InspectFut,
    InspectFut: std::future::Future<Output = Result<Value>>,
    StatusOf: Fn(&Value, &str) -> Option<(String, Option<String>)>,
{
    let config = crate::mcp::McpConfig::load_for_dir(working_dir);
    let remote = config
        .servers
        .get(server)
        .filter(|cfg| cfg.is_remote())
        .ok_or_else(|| {
            anyhow::anyhow!("MCP server \"{server}\" uses stdio; only HTTP/SSE servers sign in")
        })?;
    let url = remote.url.clone().ok_or_else(|| {
        anyhow::anyhow!("MCP server \"{server}\" uses stdio; only HTTP/SSE servers sign in")
    })?;
    let target = crate::mcp::oauth::Target::server(server, &url);
    if action == "clear-auth" {
        crate::mcp::oauth::logout_for(target)?;
        run("disconnect", Some(server)).await.ok();
        return Ok((
            inspect().await?,
            format!("Authentication cleared for {server}."),
        ));
    }
    let was_connected = status_of(&inspect().await?, server).is_some_and(|(s, _)| s == "connected");
    let options = crate::mcp::oauth::LoginOptions::from_config(remote.oauth.as_ref());
    crate::mcp::oauth::login_for(
        target,
        &options,
        crate::mcp::oauth::BrowserMode::Open,
        |_| {},
    )
    .await
    .map_err(|error| anyhow::anyhow!("Failed to authenticate {server}: {error:#}"))?;
    run("disconnect", Some(server)).await.ok();
    run("connect", Some(server)).await.ok();
    let data = inspect().await?;
    let message = match status_of(&data, server) {
        Some((status, _)) if status == "connected" && was_connected => {
            format!("Authentication successful. Reconnected to {server}.")
        }
        Some((status, _)) if status == "connected" => {
            format!("Authentication successful. Connected to {server}.")
        }
        Some((status, _)) if status == "needs authentication" => format!(
            "Got new credentials, but {server} rejected them on reconnect. Try re-authenticating."
        ),
        Some((_, Some(error))) => format!("Failed to reconnect to {server}: {error}"),
        _ => format!("Failed to reconnect to {server}."),
    };
    Ok((data, message))
}

fn role_args(args: &[String], default_label: &str) -> Result<(Option<String>, String, String)> {
    let mut model = None;
    let mut label = default_label.to_string();
    let mut index = 0;
    if let Some(first) = args.first()
        && let Some((provider, _)) = first.split_once(':')
        && matches!(
            provider,
            "openai"
                | "openai-api"
                | "claude"
                | "anthropic"
                | "openrouter"
                | "gemini"
                | "copilot"
                | "cursor"
                | "bedrock"
                | "azure"
                | "grok"
        )
    {
        model = Some(first.clone());
        index = 1;
    }
    while let Some(arg) = args.get(index) {
        match arg.as_str() {
            "--model" | "--type" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| anyhow::anyhow!("Missing value for {arg}"))?;
                if arg == "--model" {
                    model = Some(value.clone());
                } else {
                    label = value.clone();
                }
                index += 2;
            }
            "--continue" => bail!(
                "Resuming an existing subagent is unavailable here. Use the swarm resume command for that session."
            ),
            flag if flag.starts_with("--") => bail!("Unknown role launch option {flag}"),
            _ => break,
        }
    }
    Ok((model, label, args[index..].join(" ")))
}

fn skills_report(data: &Value) -> String {
    let mut report = String::from("## Loaded skills\n\n");
    let loaded = data["skills"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if loaded.is_empty() {
        report.push_str("No skills loaded. Add skills under `~/.jcode/skills/<name>/SKILL.md` or the workspace `.jcode/skills`.\n");
    }
    for skill in loaded {
        let name = skill["name"].as_str().unwrap_or("");
        let active = if data["active_skill"].as_str() == Some(name) {
            " (active)"
        } else {
            ""
        };
        report.push_str(&format!(
            "- **/{name}{active}**: {}\n  Path: `{}`\n",
            skill["description"].as_str().unwrap_or(""),
            skill["path"].as_str().unwrap_or("")
        ));
    }
    report.push_str("\n## Endorsed skills (recommended by Jcode)\n\n");
    for skill in data["endorsed"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        report.push_str(&format!(
            "- **/{}** [{}]: {}\n  Category: {}. Source: {}\n",
            skill["name"].as_str().unwrap_or(""),
            if skill["installed"] == true {
                "installed"
            } else {
                "not installed"
            },
            skill["description"].as_str().unwrap_or(""),
            skill["category"].as_str().unwrap_or(""),
            skill["source"].as_str().unwrap_or("")
        ));
        if skill["installed"] != true
            && let Some(install) = skill["install"].as_str()
        {
            report.push_str(&format!("  Install: `{install}`\n"));
        }
    }
    report.push_str("\nActivate a loaded skill using its slash command. Manage skills with the `skill_manage` tool.\n");
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Default)]
    struct NoInferenceProvider {
        tier: std::sync::Mutex<Option<String>>,
    }
    #[async_trait::async_trait]
    impl crate::provider::Provider for NoInferenceProvider {
        async fn complete(
            &self,
            _: &[crate::message::Message],
            _: &[crate::message::ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            panic!("Runtime status commands must never invoke a provider");
        }
        fn name(&self) -> &str {
            "test"
        }
        fn fork(&self) -> Arc<dyn crate::provider::Provider> {
            Arc::new(Self::default())
        }
        fn service_tier(&self) -> Option<String> {
            self.tier.lock().unwrap().clone()
        }
        fn set_service_tier(&self, tier: &str) -> Result<()> {
            *self.tier.lock().unwrap() = if tier == "off" {
                None
            } else {
                Some(tier.into())
            };
            Ok(())
        }
    }

    #[tokio::test]
    async fn background_cancel_stops_only_this_sessions_tasks() {
        let manager = crate::background::global();
        let info = manager
            .spawn("bash", "tasks-dialog-owner", |_| async {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                Ok(crate::background::TaskResult {
                    exit_code: Some(0),
                    error: None,
                    status: None,
                })
            })
            .await;
        let id = vec![info.task_id.clone()];
        assert!(background_cancel("someone-else", &id).await.is_err());
        assert!(
            background_cancel("tasks-dialog-owner", &["../x".into()])
                .await
                .is_err()
        );
        let (data, _) = background_cancel("tasks-dialog-owner", &id).await.unwrap();
        assert_eq!(data["cancelled"], true);
        let status = manager.status(&info.task_id).await.unwrap();
        assert_eq!(status.status, crate::bus::BackgroundTaskStatus::Failed);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn background_cancel_ownership_check_does_not_settle_another_sessions_task() {
        let manager = crate::background::global();
        let mut exited = std::process::Command::new("true").spawn().unwrap();
        exited.wait().unwrap();
        let info = manager.reserve_task_info();
        manager
            .register_detached_task(
                &info,
                "bash",
                None,
                "tasks-dialog-detached-owner",
                exited.id(),
                &chrono::Utc::now().to_rfc3339(),
                true,
                true,
            )
            .await;
        let id = vec![info.task_id.clone()];
        assert!(background_cancel("someone-else", &id).await.is_err());
        let raw: crate::background::TaskStatusFile =
            serde_json::from_slice(&std::fs::read(&info.status_file).unwrap()).unwrap();
        assert_eq!(
            raw.status,
            crate::bus::BackgroundTaskStatus::Running,
            "a foreign session's request must not settle or publish the task"
        );
        let (data, _) = background_cancel("tasks-dialog-detached-owner", &id)
            .await
            .unwrap();
        assert_eq!(data["cancelled"], false, "the owner's request settles it");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn runtime_commands_read_actual_state_without_inference() {
        let _lock = crate::storage::lock_test_env();
        let home = tempfile::TempDir::new().unwrap();
        let old = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", home.path());
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(value) = &self.0 {
                    crate::env::set_var("JCODE_HOME", value);
                } else {
                    crate::env::remove_var("JCODE_HOME");
                }
            }
        }
        let _restore = Restore(old);
        let provider: Arc<dyn crate::provider::Provider> = Arc::new(NoInferenceProvider::default());
        let registry = crate::tool::Registry::new(provider.clone()).await;
        let mut agent =
            Agent::new_with_initial_working_dir(provider, registry, home.path().to_str());
        for command in [
            RuntimeCommand::Skills,
            RuntimeCommand::Context,
            RuntimeCommand::Info,
            RuntimeCommand::Cache,
            RuntimeCommand::Memory,
            RuntimeCommand::Agents,
            RuntimeCommand::SubagentModel,
            RuntimeCommand::Autoreview,
            RuntimeCommand::Autojudge,
            RuntimeCommand::Transport,
            RuntimeCommand::Fast,
            RuntimeCommand::Telemetry,
        ] {
            let (data, message) =
                execute(&mut agent, command, &["status".into()], true, Value::Null)
                    .await
                    .unwrap();
            assert!(data.is_object(), "{command:?}");
            assert!(!message.is_empty(), "{command:?}");
            if command == RuntimeCommand::Skills {
                assert!(
                    data["endorsed"]
                        .as_array()
                        .is_some_and(|skills| !skills.is_empty())
                );
                assert!(message.contains("Endorsed skills"));
            }
            if command == RuntimeCommand::Context {
                assert!(data.get("messages").is_some());
                assert!(data["system_prompt"]["pending_memory_included"] == false);
            }
        }
        execute(
            &mut agent,
            RuntimeCommand::Autoreview,
            &["on".into()],
            true,
            Value::Null,
        )
        .await
        .unwrap();
        assert_eq!(agent.autoreview_enabled(), Some(true));
        execute(
            &mut agent,
            RuntimeCommand::Autojudge,
            &["off".into()],
            true,
            Value::Null,
        )
        .await
        .unwrap();
        assert_eq!(agent.autojudge_enabled(), Some(false));
        execute(
            &mut agent,
            RuntimeCommand::Agents,
            &["review".into(), "inherit".into()],
            true,
            Value::Null,
        )
        .await
        .unwrap();
        assert_eq!(agent.runtime_agent_model_overrides()["review"], "inherit");
        for alias in ["ultra", "ultrafast", "ultra-fast"] {
            let (data, _) = execute(
                &mut agent,
                RuntimeCommand::Fast,
                &[alias.into()],
                true,
                Value::Null,
            )
            .await
            .unwrap();
            assert_eq!(data["service_tier"], "ultrafast");
            assert_eq!(
                agent.provider_handle().service_tier().as_deref(),
                Some("ultrafast")
            );
        }
        agent.provider_handle().set_service_tier("off").unwrap();
        execute(&mut agent, RuntimeCommand::Fast, &[], true, Value::Null)
            .await
            .unwrap();
        assert_eq!(
            agent.provider_handle().service_tier().as_deref(),
            Some("priority")
        );
        execute(&mut agent, RuntimeCommand::Fast, &[], true, Value::Null)
            .await
            .unwrap();
        assert_eq!(agent.provider_handle().service_tier(), None);
        assert!(
            execute(&mut agent, RuntimeCommand::Subagent, &[], true, Value::Null)
                .await
                .is_err()
        );
        assert!(
            execute(
                &mut agent,
                RuntimeCommand::Transport,
                &["typo".into()],
                true,
                Value::Null
            )
            .await
            .is_err()
        );
    }
    #[test]
    fn toggle_and_status_are_distinct() {
        assert_eq!(boolean_action(&[], true, true).unwrap(), Some(false));
        assert_eq!(
            boolean_action(&["status".into()], true, true).unwrap(),
            None
        );
        assert_eq!(boolean_action(&[], false, false).unwrap(), None);
        assert!(boolean_action(&["typo".into()], false, false).is_err());
        assert!(boolean_action(&["on".into(), "off".into()], false, false).is_err());
    }
    #[test]
    fn role_arguments_preserve_model_and_task_and_reject_unsupported_resume() {
        let args = [
            "--model",
            "openai:gpt-5",
            "--type",
            "research",
            "inspect",
            "code",
        ]
        .map(str::to_string);
        assert_eq!(
            role_args(&args, "swarm").unwrap(),
            (
                Some("openai:gpt-5".into()),
                "research".into(),
                "inspect code".into()
            )
        );
        let args = ["openai:gpt-5", "inspect", "code"].map(str::to_string);
        assert_eq!(
            role_args(&args, "review").unwrap().0.as_deref(),
            Some("openai:gpt-5")
        );
        assert!(role_args(&["--model".into()], "swarm").is_err());
        assert!(role_args(&["--continue".into(), "session".into()], "swarm").is_err());
    }
}
