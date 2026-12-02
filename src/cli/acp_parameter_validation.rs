use super::*;

pub(super) fn cwd_from_params(params: &Value) -> std::result::Result<PathBuf, String> {
    let cwd = match params.get("cwd").and_then(Value::as_str) {
        Some(cwd) if !cwd.trim().is_empty() => PathBuf::from(cwd),
        _ => std::env::current_dir().map_err(|err| err.to_string())?,
    };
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
    let Some(cwd) = params
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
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

/// Convert ACP `mcpServers` into Claude Code `mcpServers` entries keyed by
/// name, for the daemon session. Stdio (`{name, command, args, env}`) and
/// Streamable HTTP (`{type: "http", name, url, headers}`) are supported; SSE
/// is rejected because `initialize` advertises `mcpCapabilities.sse: false`.
/// Any malformed entry fails the whole request with its index, never silently.
pub(super) fn acp_mcp_servers(
    params: &Value,
) -> std::result::Result<std::collections::BTreeMap<String, Value>, String> {
    let entries = match params.get("mcpServers") {
        None | Some(Value::Null) => return Ok(Default::default()),
        Some(Value::Array(entries)) => entries,
        Some(_) => return Err("ACP mcpServers must be an array".to_string()),
    };
    let mut servers = std::collections::BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let (name, server) =
            acp_mcp_server(entry).map_err(|err| format!("ACP mcpServers[{index}]: {err}"))?;
        if servers.insert(name.clone(), server).is_some() {
            return Err(format!(
                "ACP mcpServers[{index}]: duplicate server name '{name}'"
            ));
        }
    }
    Ok(servers)
}

fn acp_mcp_server(entry: &Value) -> std::result::Result<(String, Value), String> {
    let entry = entry.as_object().ok_or("entry must be an object")?;
    let text = |key: &str| -> std::result::Result<String, String> {
        entry
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("missing non-empty string `{key}`"))
    };
    let name = text("name")?;
    match entry.get("type").and_then(Value::as_str).unwrap_or("stdio") {
        "stdio" => {
            let command = text("command")?;
            let args = match entry.get("args") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(args)) => args
                    .iter()
                    .map(|arg| arg.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()
                    .ok_or("`args` must be an array of strings")?,
                Some(_) => return Err("`args` must be an array of strings".to_string()),
            };
            let env = name_value_pairs(entry.get("env"), "env")?;
            Ok((
                name,
                json!({"type": "stdio", "command": command, "args": args, "env": env}),
            ))
        }
        "http" => {
            let url = text("url")?;
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err("`url` must be an http:// or https:// URL".to_string());
            }
            let headers = name_value_pairs(entry.get("headers"), "headers")?;
            Ok((
                name,
                json!({"type": "http", "url": url, "headers": headers}),
            ))
        }
        other => Err(format!(
            "unsupported MCP transport `{other}` (supported: stdio, http)"
        )),
    }
}

/// ACP `[{name, value}]` list as a JSON object.
fn name_value_pairs(value: Option<&Value>, field: &str) -> std::result::Result<Value, String> {
    let mut map = serde_json::Map::new();
    let items = match value {
        None | Some(Value::Null) => return Ok(Value::Object(map)),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(format!("`{field}` must be an array of {{name, value}}")),
    };
    for item in items {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty());
        let value = item.get("value").and_then(Value::as_str);
        let (Some(name), Some(value)) = (name, value) else {
            return Err(format!("`{field}` entries must be {{name, value}} strings"));
        };
        map.insert(name.to_string(), Value::String(value.to_string()));
    }
    Ok(Value::Object(map))
}

/// A fork accepts the same options as `session/load`. Its `mcpServers` run for
/// the copy (see `acp_mcp_servers`), but Jcode has no session cursors yet:
/// reject one rather than silently forking the whole session.
pub(super) fn validate_session_fork_params(params: &Value) -> std::result::Result<(), String> {
    if params
        .get("cursorId")
        .is_some_and(|cursor_id| !cursor_id.is_null())
    {
        return Err("ACP session cursors are not supported".to_string());
    }
    Ok(())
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
