use super::*;

/// Upstream name for the required-cwd check: `session/new` and
/// `session/load`/`session/resume` call sites in `acp.rs`.
pub(super) fn cwd_from_params(params: &Value) -> std::result::Result<PathBuf, String> {
    required_cwd_from_params(params)
}

/// `session/new`, `session/load` and `session/resume` require an absolute
/// `cwd`; jcode must not substitute its own process directory silently.
pub(super) fn required_cwd_from_params(params: &Value) -> std::result::Result<PathBuf, String> {
    // Paths can carry meaningful trailing spaces; only blank-check, never
    // trim the value used.
    let cwd = params
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.trim().is_empty())
        .ok_or_else(|| "Missing required cwd".to_string())?;
    let cwd = PathBuf::from(cwd);
    if !cwd.is_absolute() {
        return Err(format!("ACP cwd must be absolute: {}", cwd.display()));
    }
    Ok(cwd)
}

/// A fork may omit `cwd` to keep the saved working directory, but a value it does
/// send must be absolute: the copy is opened by another surface.
pub(super) fn optional_absolute_cwd(
    params: &Value,
) -> std::result::Result<Option<PathBuf>, String> {
    // Same rule as required cwd: blank-check without trimming, since the
    // path value itself is preserved.
    let Some(cwd) = params
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.trim().is_empty())
    else {
        return Ok(None);
    };
    let cwd = PathBuf::from(cwd);
    if !cwd.is_absolute() {
        return Err(format!("ACP cwd must be absolute: {}", cwd.display()));
    }
    Ok(Some(cwd))
}

pub(super) fn required_session_id(params: &Value) -> std::result::Result<String, String> {
    params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Missing required sessionId".to_string())
}

pub(super) fn validate_acp_mcp_servers(params: &Value) -> std::result::Result<(), String> {
    match params.get("mcpServers") {
        None | Some(Value::Null) => Ok(()),
        // Session-scoped MCP is not supported yet, but rejecting this required
        // ACP field prevents hosts with MCP servers from creating a session.
        Some(Value::Array(_)) => Ok(()),
        Some(_) => Err("ACP mcpServers must be an array".to_string()),
    }
}

/// A fork accepts the same options as `session/load`, but Jcode does not support
/// session-scoped MCP or cursors yet. Reject both rather than silently forking
/// the whole session with options the client did not get.
pub(super) fn validate_session_fork_params(params: &Value) -> std::result::Result<(), String> {
    if params
        .get("cursorId")
        .is_some_and(|cursor_id| !cursor_id.is_null())
    {
        return Err("ACP session cursors are not supported".to_string());
    }
    match params.get("mcpServers") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Array(servers)) if servers.is_empty() => Ok(()),
        Some(Value::Array(_)) => {
            Err("ACP session-scoped MCP servers are not supported".to_string())
        }
        Some(_) => Err("ACP mcpServers must be an array".to_string()),
    }
}

/// Read an explicit skill selection from ACP prompt metadata. Accepts
/// `_meta.jcode.skill`, `_meta.jcode.activeSkill`, `_meta.skill`, and
/// `_meta.activeSkill`.
pub(super) fn explicit_skill_from_params(params: &Value) -> Option<String> {
    let meta = params.get("_meta")?;
    [meta.get("jcode"), Some(meta)]
        .into_iter()
        .flatten()
        .flat_map(|object| ["skill", "activeSkill", "active_skill"].map(|key| object.get(key)))
        .flatten()
        .filter_map(Value::as_str)
        .map(|name| name.trim().trim_start_matches(['/', '$']).trim())
        .find(|name| !name.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
#[path = "acp_parameter_validation_tests.rs"]
mod parameter_validation_tests;
