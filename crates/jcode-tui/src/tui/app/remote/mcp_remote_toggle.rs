//! Client side of the daemon-routed `/mcp` toggle. (Greptile 4836202149)
//!
//! A remote client's `mcp_manager` and `registry` are placeholders: the
//! daemon's copies own the live connections and the prompt's tool set. Sending
//! the toggle to the daemon via a `mcp` runtime command flips the state the
//! running agent actually uses, and the reply text (the shared `mcp` tool's
//! own output) is surfaced in the transcript instead of a client-side claim.

use super::*;
use crate::tui::backend::RemoteConnection;

/// Parse and forward `/mcp <action> [server]` to the daemon. Returns `Ok(true)`
/// when the input was a `/mcp` invocation (handled), `Ok(false)` otherwise.
pub(super) async fn try_remote_mcp_toggle(
    app: &mut App,
    remote: &mut RemoteConnection,
    trimmed: &str,
) -> anyhow::Result<bool> {
    let Some(rest) = trimmed.strip_prefix("/mcp") else {
        return Ok(false);
    };
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return Ok(false);
    }
    let rest = rest.trim();
    let action = match rest.split_whitespace().next() {
        None | Some("status") => "status",
        Some("enable") => "enable",
        Some("disable") => "disable",
        _ => {
            app.push_display_message(DisplayMessage::error(
                "Usage: /mcp status, /mcp enable <server>, /mcp disable <server>".to_string(),
            ));
            return Ok(true);
        }
    };
    if action == "status" {
        // Status reads config the client can also read; keep it local so the
        // command stays available even while the daemon is mid-turn. The
        // client manager has no live connections, so a blocking refresh would
        // only wipe the daemon-reported names; show config state instead.
        // (4837151057)
        app.mcp_config = crate::mcp::McpConfig::load_for_dir(
            app.session.working_dir.as_deref().map(std::path::Path::new),
        );
        app.command_suggestions_cache.replace(None);
        app.push_display_message(DisplayMessage::system(format_mcp_status_local(app)));
        return Ok(true);
    }
    // Server names may contain spaces; everything after the action is the
    // name. (4837151031)
    let server = rest
        .split_once(char::is_whitespace)
        .map(|(_, tail)| tail.trim())
        .unwrap_or("")
        .to_string();
    if server.is_empty() {
        app.push_display_message(DisplayMessage::error(format!(
            "Usage: /mcp {action} <server>"
        )));
        return Ok(true);
    }
    // The daemon runs the shared `mcp` tool toggle against its live manager
    // and registry, so the running agent immediately loses or gains the
    // server's tools.
    remote
        .runtime_command("mcp", vec![action.to_string(), server])
        .await?;
    app.set_status_notice("Requested remote MCP toggle");
    Ok(true)
}

fn format_mcp_status_local(app: &App) -> String {
    if app.mcp_config.servers.is_empty() {
        return "MCP servers: none configured. Add servers to ~/.jcode/mcp.json.".to_string();
    }
    let mut servers: Vec<_> = app.mcp_config.servers.iter().collect();
    servers.sort_by(|a, b| a.0.cmp(b.0));
    let mut lines = vec!["MCP servers (client view; ask the daemon for live state):".to_string()];
    for (name, config) in servers {
        let state = if config.is_enabled() {
            "enabled"
        } else {
            "disabled"
        };
        lines.push(format!("• {name}: {state}"));
    }
    lines.join("\n")
}
