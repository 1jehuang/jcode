//! Local `/mcp enable|disable` implementation, split out of `commands.rs`
//! only to keep that oversized file flat under the size budget.

use std::sync::Arc;

use super::{App, DisplayMessage};
use crate::bus::{Bus, BusEvent};

pub(crate) fn toggle_mcp_server_from_tui(app: &mut App, server_name: &str, enable: bool) {
    // Shared persist+flip flow (same one the `mcp` tool uses), so both paths
    // agree on flag semantics and the saved file.
    let (server_config, persistence) =
        match crate::mcp::mcp_toggle::persist_toggle(&app.mcp_config, server_name, enable) {
            Ok(result) => result,
            Err(_) => {
                app.push_display_message(DisplayMessage::error(format!(
                    "MCP server '{server_name}' not found. Add it to ~/.jcode/mcp.json first."
                )));
                return;
            }
        };

    // TUI path treats a failed save as fatal: tell the user instead of
    // silently diverging from the config on disk.
    if !persistence.save_ok {
        let reason = persistence
            .save_error
            .clone()
            .unwrap_or_else(|| "unknown error".to_string());
        let target = persistence
            .path
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "~/.jcode/mcp.json".to_string());
        app.push_display_message(DisplayMessage::error(format!(
            "Failed to save MCP config to {target}: {reason}"
        )));
        return;
    }

    let Some(config_path) = persistence.path.clone() else {
        return;
    };

    let mut pending_reload = false;
    app.mcp_config = crate::mcp::McpConfig::load_for_dir(
        app.session.working_dir.as_deref().map(std::path::Path::new),
    );
    app.command_suggestions_cache.replace(None);

    // `reload_config` only needs `&self` (config sits behind an interior
    // lock), so a read guard suffices even while a connect is in flight.
    if let Ok(manager) = app.mcp_manager.try_read() {
        manager.reload_config();
    } else {
        // A busy manager must still see the flip: defer the reload to the
        // background task instead of skipping it. (Greptile 4817607184)
        pending_reload = true;
    }

    // Spawn async background work so the sync handler returns immediately.
    // Disable: disconnect the server and unregister its tool proxies so they
    // vanish from the prompt. Enable: connect and register tools. The shared
    // `mcp_toggle` service is the same one the `mcp` tool calls.
    let manager = Arc::clone(&app.mcp_manager);
    let registry = app.registry.clone();
    let server_name_owned = server_name.to_string();
    tokio::spawn(async move {
        if pending_reload {
            manager.read().await.reload_config();
        }
        let connect_error = if enable {
            // Connect the server and register its tools.
            let (_, connect_error) = crate::mcp::mcp_toggle::connect_and_register(
                &manager,
                &server_name_owned,
                &server_config,
                Some(&registry),
            )
            .await;
            connect_error
        } else {
            // Disconnect the server and unregister its tool proxies.
            crate::mcp::mcp_toggle::disconnect_and_unregister(
                &manager,
                &server_name_owned,
                Some(&registry),
            )
            .await;
            None
        };

        // McpStatus-equivalent for the local path: refresh the UI's cached
        // server/tool state on the bus loop once the background work is done.
        Bus::global().publish(BusEvent::McpToggleCompleted(
            crate::bus::McpToggleCompleted {
                server: server_name_owned,
                enable,
                connect_error,
            },
        ));
    });

    // The flag flip is already saved and applied to the manager's config; the
    // connect/disconnect is still running in the background. Report the
    // pending state now and let `McpToggleCompleted` refresh the cache once
    // the background work finishes.
    let pending_state = if enable { "enabled" } else { "disabling…" };
    app.set_status_notice(format!("MCP {server_name}: {pending_state}"));
    app.push_display_message(DisplayMessage::system(format!(
        "MCP server '{server_name}' {pending_state}. Saved to {}.",
        config_path.display()
    )));
}
