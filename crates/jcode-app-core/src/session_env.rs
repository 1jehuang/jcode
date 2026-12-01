//! Ephemeral per-session overrides for tool subprocesses.
//!
//! These values may be credentials. Never log or persist this registry. Each
//! launch takes an owned snapshot, so updates cannot change accepted jobs.
//! Overrides are lost on daemon restart and must be reapplied before resuming.

use anyhow::{Result, bail};
use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, RwLock};

static SESSION_ENV: LazyLock<RwLock<HashMap<String, HashMap<String, String>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

type SessionMcpServers = BTreeMap<String, crate::mcp::McpServerConfig>;

/// MCP servers a client supplied for one session (ACP `mcpServers`). Same
/// rules as the env registry: may hold credentials, never log or persist.
static SESSION_MCP: LazyLock<RwLock<HashMap<String, SessionMcpServers>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Replace a session's client-supplied MCP servers (Subscribe `mcp_servers`,
/// Claude Code `mcpServers` entries). Entries that do not describe a runnable
/// stdio or HTTP server are skipped with a warning naming only the server.
/// Every server runs owned by this session, never in the shared pool.
pub fn set_session_mcp_servers(
    session_id: &str,
    raw: BTreeMap<String, serde_json::Value>,
) -> SessionMcpServers {
    let mut servers = SessionMcpServers::new();
    for (name, value) in raw {
        let parsed = serde_json::from_value::<crate::mcp::McpServerConfig>(value)
            .ok()
            .filter(|config| {
                !name.trim().is_empty()
                    && config.is_runnable()
                    && config.remote_transport() != Some(crate::mcp::RemoteTransport::LegacySse)
            });
        match parsed {
            Some(mut config) => {
                config.shared = false;
                config.enabled = None;
                config.disabled = None;
                servers.insert(name, config);
            }
            None => crate::logging::warn(&format!(
                "Ignoring session MCP server '{name}': not a runnable stdio or HTTP server"
            )),
        }
    }
    let mut entries = SESSION_MCP.write().unwrap_or_else(|e| e.into_inner());
    if servers.is_empty() {
        entries.remove(session_id);
    } else {
        entries.insert(session_id.to_owned(), servers.clone());
    }
    servers
}

/// What a provider that runs its own tools (Claude Code) needs for this
/// session: the tool env overlay and the client MCP servers, the latter as
/// clean Claude Code `mcpServers` entries.
pub fn session_launch_context(session_id: &str) -> jcode_provider_core::SessionLaunchContext {
    let mcp_servers = session_mcp_servers(session_id)
        .into_iter()
        .map(|(name, config)| {
            let entry = if config.is_remote() {
                serde_json::json!({"type": "http", "url": config.url, "headers": config.headers})
            } else {
                serde_json::json!({
                    "type": "stdio",
                    "command": config.command,
                    "args": config.args,
                    "env": config.env,
                })
            };
            (name, entry)
        })
        .collect();
    jcode_provider_core::SessionLaunchContext {
        env: session_env(session_id).into_iter().collect(),
        mcp_servers,
    }
}

/// Owned snapshot of a session's client-supplied MCP servers.
pub fn session_mcp_servers(session_id: &str) -> SessionMcpServers {
    SESSION_MCP
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned()
        .unwrap_or_default()
}

/// Replace all overrides atomically. An empty map clears the entry.
/// Invalid updates leave the previous values untouched. Errors never include
/// keys or values, since either could contain confidential caller input.
pub fn set_session_env(session_id: &str, env: HashMap<String, String>) -> Result<()> {
    for (key, value) in &env {
        if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
            bail!(
                "Invalid session environment: keys must be nonempty and contain neither '=' nor NUL, and values must not contain NUL"
            );
        }
        if key.to_ascii_uppercase().starts_with("JCODE_") {
            bail!("Session environment cannot override reserved JCODE_* variables");
        }
    }
    let mut entries = SESSION_ENV.write().unwrap_or_else(|e| e.into_inner());
    if env.is_empty() {
        entries.remove(session_id);
    } else {
        entries.insert(session_id.to_owned(), env);
    }
    crate::tool::session_http::prune(&entries);
    Ok(())
}

/// Hold the registry read lock through client selection so cleanup cannot race it.
pub(crate) fn with_session_env<T>(
    session: &str,
    f: impl FnOnce(&HashMap<String, String>) -> T,
) -> T {
    let entries = SESSION_ENV.read().unwrap_or_else(|e| e.into_inner());
    let empty = HashMap::new();
    f(entries.get(session).unwrap_or(&empty))
}

/// Return an owned launch-time snapshot. Do not serialize it into diagnostics.
pub fn session_env(session_id: &str) -> HashMap<String, String> {
    SESSION_ENV
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .map_or_else(HashMap::new, Clone::clone)
}

/// Give a child an independent copy of its parent's current overrides.
pub fn inherit_session_env(parent: &str, child: &str) {
    let mut entries = SESSION_ENV.write().unwrap_or_else(|e| e.into_inner());
    if let Some(env) = entries.get(parent).cloned() {
        entries.insert(child.to_owned(), env);
    } else {
        entries.remove(child);
    }
    crate::tool::session_http::prune(&entries);
}

/// Forget a destroyed session. Already-launched jobs retain their snapshots.
pub fn remove_session_env(session_id: &str) {
    SESSION_MCP
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session_id);
    let mut entries = SESSION_ENV.write().unwrap_or_else(|e| e.into_inner());
    entries.remove(session_id);
    crate::tool::session_http::prune(&entries);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(value: &str) -> HashMap<String, String> {
        HashMap::from([("HTTPS_PROXY".into(), value.into())])
    }

    #[test]
    fn invalid_updates_are_atomic_and_do_not_disclose_input() {
        let sid = "env-invalid-update";
        set_session_env(sid, vars("original")).unwrap();
        for (key, value) in [
            ("", "secret"),
            ("secret=key", "secret"),
            ("secret\0key", "secret"),
            ("KEY", "secret\0value"),
            ("JCODE_SESSION_ID", "secret"),
            ("jcode_internal", "secret"),
        ] {
            let err =
                set_session_env(sid, HashMap::from([(key.into(), value.into())])).unwrap_err();
            assert!(!err.to_string().contains("secret"));
            assert_eq!(session_env(sid), vars("original"));
        }
        remove_session_env(sid);
    }

    #[test]
    fn snapshots_and_children_are_independent_and_cleanup_removes_entries() {
        let parent = "env-parent";
        let child = "env-child";
        let other = "env-other";
        set_session_env(parent, vars("parent")).unwrap();
        set_session_env(other, vars("other")).unwrap();
        let snapshot = session_env(parent);
        inherit_session_env(parent, child);
        set_session_env(parent, vars("replacement")).unwrap();
        assert_eq!(snapshot, vars("parent"));
        assert_eq!(session_env(child), vars("parent"));
        assert_eq!(session_env(other), vars("other"));
        set_session_env(parent, HashMap::new()).unwrap();
        assert!(!SESSION_ENV.read().unwrap().contains_key(parent));
        remove_session_env(child);
        assert!(!SESSION_ENV.read().unwrap().contains_key(child));
        assert_eq!(snapshot, vars("parent"));
        remove_session_env(other);
    }

    #[test]
    fn session_mcp_servers_are_validated_owned_and_removed_with_the_session() {
        let sid = "mcp-session-registry";
        let raw = BTreeMap::from([
            (
                "t3-code".to_string(),
                serde_json::json!({"command": "node", "args": ["bridge.js"], "env": {"A": "1"}}),
            ),
            (
                "web".to_string(),
                serde_json::json!({"type": "http", "url": "http://127.0.0.1:9/mcp"}),
            ),
            ("no-command".to_string(), serde_json::json!({"args": ["x"]})),
            (
                "sse".to_string(),
                serde_json::json!({"type": "sse", "url": "http://127.0.0.1:9/sse"}),
            ),
            ("garbage".to_string(), serde_json::json!(42)),
        ]);
        let kept = set_session_mcp_servers(sid, raw);
        assert_eq!(kept.keys().collect::<Vec<_>>(), ["t3-code", "web"]);
        assert!(kept.values().all(|config| !config.shared));
        assert_eq!(session_mcp_servers(sid)["t3-code"].env["A"], "1");
        assert!(session_mcp_servers("another-session").is_empty());
        let context = session_launch_context(sid);
        assert_eq!(
            context.mcp_servers["t3-code"],
            serde_json::json!({"type": "stdio", "command": "node", "args": ["bridge.js"], "env": {"A": "1"}})
        );
        assert_eq!(
            context.mcp_servers["web"],
            serde_json::json!({"type": "http", "url": "http://127.0.0.1:9/mcp", "headers": {}})
        );
        remove_session_env(sid);
        assert!(session_mcp_servers(sid).is_empty());

        set_session_mcp_servers(
            sid,
            BTreeMap::from([("a".into(), serde_json::json!({"command": "x"}))]),
        );
        set_session_mcp_servers(sid, BTreeMap::new());
        assert!(!SESSION_MCP.read().unwrap().contains_key(sid));
    }
}
