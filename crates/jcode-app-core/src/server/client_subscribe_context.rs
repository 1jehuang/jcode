use super::*;

/// Empty windows exist only in the transient handoff store after exec.
/// Keep provider selection and Subscribe dispatch consistent with restore.
pub(super) fn has_saved_target(id: &str) -> bool {
    crate::session::session_exists(id) || crate::session::has_reload_handoff(id)
}

pub(super) fn required_subscribe_working_dir(
    working_dir: Option<&str>,
) -> std::result::Result<&str, String> {
    let working_dir = working_dir
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .ok_or_else(|| "Subscribe requires the client's working directory".to_string())?;
    if !Path::new(working_dir).is_absolute() {
        return Err("Subscribe working_dir must be an absolute path".to_string());
    }
    Ok(working_dir)
}

pub(super) fn initial_subscribe_working_dir(
    request: &Request,
) -> std::result::Result<String, String> {
    match request {
        Request::Subscribe {
            working_dir,
            continue_on_disconnect,
            ..
        } => validated_subscribe_working_dir(working_dir.as_deref(), *continue_on_disconnect)
            .map(str::to_string),
        _ => Err(
            "Client must Subscribe with a working_dir before sending stateful requests".to_string(),
        ),
    }
}

/// A reattachment names an existing session, not a new client working directory.
/// Resolve an omitted cwd before provisional initialization, never from the
/// daemon/bridge process cwd. Idle empty sessions may exist only in memory.
pub(super) async fn resolve_target_subscribe_working_dir(
    request: &mut Request,
    sessions: &SessionAgents,
    members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
) -> std::result::Result<(), String> {
    let Request::Subscribe {
        working_dir,
        target_session_id,
        require_live,
        relay_handoff,
        allow_session_takeover,
        continue_on_disconnect,
        client_has_local_history,
        history_base,
        ..
    } = request
    else {
        return Ok(());
    };
    if relay_handoff.is_some() {
        // A guarded handoff may not resolve a missing target/cwd from a
        // live agent, a startup stub or a temporary session.
        if *require_live
            || *allow_session_takeover
            || *continue_on_disconnect
            || *client_has_local_history
            || history_base.is_some()
            || target_session_id.as_deref().is_none_or(str::is_empty)
        {
            return Err(crate::serverless_client::UNVERIFIED.to_owned());
        }
        return required_subscribe_working_dir(working_dir.as_deref())
            .map(|_| ())
            .map_err(|_| crate::serverless_client::UNVERIFIED.to_owned());
    }
    let Some(target) = target_session_id else {
        if *require_live {
            return Err("Unknown session: require_live needs a target_session_id".to_string());
        }
        return Ok(());
    };
    if working_dir.is_some() && !*require_live {
        return Ok(());
    }
    let live = sessions.read().await.get(target).cloned();
    let resolved = if let Some(live) = live {
        if working_dir.is_some() {
            return Ok(());
        }
        // Contention is expected during a turn, not a failed session lookup.
        let idle_cwd = match live.try_lock() {
            Ok(agent) => agent.working_dir().map(str::to_string),
            Err(_) => None,
        };
        if idle_cwd.is_some() {
            idle_cwd
        } else {
            // A generating Agent owns its mutex. The member records the same
            // session root, so attaching must not wait for the model turn.
            members
                .read()
                .await
                .get(target)
                .and_then(|member| member.working_dir.as_ref())
                .map(|path| path.to_string_lossy().into_owned())
        }
    } else if *require_live {
        return Err(super::super::client_session::not_live_message(target));
    } else {
        let session = crate::session::Session::load_startup_stub(target).map_err(|error| {
            format!("Unknown session '{target}' or session could not be loaded for attachment: {error:#}")
        })?;
        session.working_dir
    };
    *working_dir = Some(resolved.ok_or_else(|| {
        format!("Unknown session '{target}' or session has no working directory")
    })?);
    Ok(())
}

pub(super) fn validated_subscribe_working_dir(
    working_dir: Option<&str>,
    remote_continuation: bool,
) -> std::result::Result<&str, String> {
    let working_dir = required_subscribe_working_dir(working_dir)?;
    if remote_continuation && !Path::new(working_dir).is_dir() {
        return Err(format!(
            "Remote working directory must exist and be a directory on the server: {working_dir}"
        ));
    }
    Ok(working_dir)
}

pub(super) fn new_session_system_prompt<'a>(
    provisional_session: bool,
    target_session_id: Option<&str>,
    system_prompt: Option<&'a str>,
) -> Option<&'a str> {
    if provisional_session && target_session_id.is_none() {
        system_prompt
    } else {
        None
    }
}

pub(super) fn initial_subscribe_terminal_env(request: &Request) -> Vec<(String, String)> {
    match request {
        Request::Subscribe { terminal_env, .. } => terminal_env.clone(),
        _ => Vec::new(),
    }
}

/// Record the client's session MCP servers before the resume or subscribe
/// builds that session's MCP manager. As in the resume check, a target that
/// does not exist yet becomes a new session under the client's own id.
pub(super) async fn record_session_mcp_servers(
    target: Option<&str>,
    client_session_id: &str,
    sessions: &SessionAgents,
    servers: std::collections::BTreeMap<String, serde_json::Value>,
) {
    let session_id = match target {
        Some(target)
            if crate::session::session_exists(target)
                || sessions.read().await.contains_key(target) =>
        {
            target
        }
        _ => client_session_id,
    };
    crate::session_env::set_session_mcp_servers(session_id, servers);
}

pub(super) async fn apply_creation_overrides(
    agent: &Mutex<Agent>,
    provisional: bool,
    target: Option<&str>,
    tool_allowlist: Option<Vec<String>>,
    prompt: Option<&str>,
) -> anyhow::Result<()> {
    if let Some(names) = tool_allowlist {
        anyhow::ensure!(
            provisional && target.is_none(),
            "Tool restrictions require a fresh session"
        );
        agent.lock().await.set_creation_tool_allowlist(names)?;
    }
    if let Some(prompt) = new_session_system_prompt(provisional, target, prompt) {
        agent.lock().await.set_system_prompt(prompt);
    }
    Ok(())
}
