//! Shared MCP server toggle service.
//!
//! Both the `mcp` management tool (agent-facing) and the TUI `/mcp
//! enable|disable` command flip a server's enabled flag, persist the change to
//! `~/.jcode/mcp.json`, refresh the manager's in-memory config, and connect or
//! disconnect the server while (un)registering its tool proxies. That flow
//! used to live twice with divergent error handling; this module is the single
//! implementation. Call sites decide how to react to the result: both the
//! tool and the TUI command stop on a failed save and report it, so the
//! in-memory state never diverges from the config on disk.
//!
//! Registry access goes through [`ToolRegistrar`], implemented by the
//! app-core tool registry, so this module stays independent of that type.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use jcode_tool_core::Tool;
use tokio::sync::RwLock;

use super::manager::McpManager;
use super::protocol::{McpConfig, McpServerConfig};

/// Sink for the tool proxies a toggle adds or removes. Implemented by the
/// app-core registry; keeping the trait here lets the shared toggle flow live
/// in `jcode-base`.
#[async_trait]
pub trait ToolRegistrar: Send + Sync {
    async fn register_tool(&self, name: String, tool: Arc<dyn Tool>);
    /// Remove every tool owned by `server_name`. Exact MCP identity, never a
    /// lossy normalized prefix.
    async fn unregister_tools_for(&self, server_name: &str);
}

/// Result of persisting the toggled config, so callers can phrase their
/// user-facing text honestly. A `save_ok=false` result means the toggle must
/// be treated as not applied: callers check it before touching the manager
/// or registry (the tool and the TUI command both stop on save failure).
#[derive(Debug)]
pub struct TogglePersistence {
    /// Path the config was written to, when the jcode dir resolved.
    pub path: Option<std::path::PathBuf>,
    /// Whether the file write succeeded (false also when the jcode dir
    /// failed to resolve; the toggle is then not applied at all).
    pub save_ok: bool,
    /// Why the save failed, so callers that surface errors (the TUI) can show
    /// the cause instead of just "it failed".
    pub save_error: Option<String>,
}

impl TogglePersistence {
    /// Suffix describing the save outcome, for user-facing text. Only
    /// reachable with `save_ok=true` in current callers (both stop on
    /// failure); kept accurate for any future caller.
    pub fn describe(&self) -> String {
        match (&self.path, self.save_ok) {
            (Some(path), true) => format!("Config saved to {}.", path.display()),
            (Some(path), false) => format!(
                "Config NOT saved (write to {} failed); the toggle did not apply.",
                path.display()
            ),
            (None, _) => "Config NOT saved (could not resolve ~/.jcode).".to_string(),
        }
    }
}

/// Cross-process exclusive lock for the `mcp.json` read-modify-write in
/// [`persist_toggle`]: the agent tool and a TUI window can be two separate
/// processes, so an in-process mutex cannot serialize them.
///
/// `flock` on a sidecar lock file matches how the repo locks elsewhere
/// (selfdev build lock, harness API bridge). The lock must not sit on
/// `mcp.json` itself: `save_to_file` reopens the json path, so an fd locked
/// on the old inode would stop guarding the live file. `LOCK_EX` blocks
/// rather than skips because the write is fast and rare, and a dropped
/// toggle would be worse than a millisecond wait.
#[derive(Debug)]
pub(crate) struct McpConfigLock {
    #[cfg(unix)]
    /// Held for its flock; dropping it closes the fd and releases the lock.
    #[allow(dead_code)]
    file: std::fs::File,
    #[cfg(windows)]
    /// Held for its LockFileEx range; dropping closes the handle.
    #[allow(dead_code)]
    file: std::fs::File,
}

impl McpConfigLock {
    #[cfg(unix)]
    fn acquire(jcode_dir: &std::path::Path) -> anyhow::Result<Self> {
        let lock_path = jcode_dir.join("mcp.json.lock");
        std::fs::create_dir_all(jcode_dir)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        // The kernel releases flock on close, so a crashed holder never
        // wedges the config.
        jcode_sys::flock(&file, libc::LOCK_EX)?;
        Ok(McpConfigLock { file })
    }

    #[cfg(not(unix))]
    fn acquire(jcode_dir: &std::path::Path) -> anyhow::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        let lock_path = jcode_dir.join("mcp.json.lock");
        std::fs::create_dir_all(jcode_dir)?;
        // LockFileEx blocks in the kernel until the range is free, so a
        // competing process waits instead of silently racing the save. The
        // handle close releases the lock, including on a crashed holder.
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)?;
        unsafe {
            let handle = file.as_raw_handle();
            // Whole-file range (0..u64::MAX split per the API's two u32s).
            let mut overlapped = std::mem::zeroed();
            windows_sys::Win32::Storage::FileSystem::LockFileEx(
                handle as _,
                windows_sys::Win32::Storage::FileSystem::LOCKFILE_EXCLUSIVE_LOCK
                    | windows_sys::Win32::Storage::FileSystem::LOCKFILE_FAIL_IMMEDIATELY,
                0,
                u32::MAX,
                u32::MAX,
                &mut overlapped,
            );
        }
        Ok(McpConfigLock { file })
    }
}

/// Take the same cross-process lock [`persist_toggle`] uses, for the first-run
/// Codex import: the import re-checks the file's existence under this lock, so
/// a concurrent toggle save cannot be overwritten by the imported snapshot.
/// (Greptile 4835634496)
pub(crate) fn lock_for_import(jcode_dir: &std::path::Path) -> anyhow::Result<McpConfigLock> {
    McpConfigLock::acquire(jcode_dir)
}

/// Flip a server's enabled flag and persist the new config to
/// `~/.jcode/mcp.json`. Sync and lock-free so both the async tool path and the
/// sync TUI command can call it before doing their async work. The caller
/// decides whether a save failure is fatal; the event log gets a
/// `toggle_save_failed` warn entry either way.
///
/// The write is serialized across processes with [`McpConfigLock`], and the
/// file is re-read *inside* the lock: a snapshot taken before acquiring could
/// clobber a toggle another process persisted in between. The caller's
/// in-memory config is untouched, matching its pre-lock behavior.
pub fn persist_toggle(
    config: &McpConfig,
    server_name: &str,
    enable: bool,
) -> anyhow::Result<(McpServerConfig, TogglePersistence)> {
    let mut server_config = config.servers.get(server_name).cloned().ok_or_else(|| {
        anyhow::anyhow!(
            "Server '{}' not found in MCP config. Add it to ~/.jcode/mcp.json first.",
            server_name
        )
    })?;

    server_config.disabled = Some(!enable);
    server_config.enabled = Some(enable);

    let persistence = match crate::storage::jcode_dir() {
        Ok(jcode_dir) => {
            let mcp_path = jcode_dir.join("mcp.json");
            let lock_result = McpConfigLock::acquire(&jcode_dir)
                .and_then(|_lock| {
                    let mut saved_config = McpConfig::default();
                    match McpConfig::load_from_file(&mcp_path) {
                        Ok(disk) => saved_config = disk,
                        Err(e) if mcp_path.exists() => {
                            return Err(anyhow::anyhow!(
                                "could not read existing {}: {e}",
                                mcp_path.display()
                            ));
                        }
                        _ => {}
                    }
                    if let Some(disk_server) = saved_config.servers.get(server_name) {
                        let mut fresh = disk_server.clone();
                        fresh.enabled = Some(enable);
                        fresh.disabled = Some(!enable);
                        saved_config.servers.insert(server_name.to_string(), fresh);
                    } else {
                        saved_config
                            .servers
                            .insert(server_name.to_string(), server_config.clone());
                    }
                    saved_config.save_to_file(&mcp_path)
                })
                .map_err(|e: anyhow::Error| e.to_string());
            match lock_result {
                Ok(()) => TogglePersistence {
                    path: Some(mcp_path),
                    save_ok: true,
                    save_error: None,
                },
                Err(e) => {
                    crate::logging::event_warn(
                        "MCP_LIFECYCLE",
                        vec![
                            ("phase", "toggle_save_failed".to_string()),
                            ("server", server_name.to_string()),
                            ("error", e.clone()),
                        ],
                    );
                    TogglePersistence {
                        path: Some(mcp_path),
                        save_ok: false,
                        save_error: Some(e),
                    }
                }
            }
        }
        Err(e) => TogglePersistence {
            path: None,
            save_ok: false,
            save_error: Some(e.to_string()),
        },
    };

    Ok((server_config, persistence))
}

/// Connect the (just enabled) server and register its tool proxies in the
/// optional registrar. Returns the number of tools the server exposes and any
/// connection error; on error nothing is registered.
pub async fn connect_and_register(
    manager: &Arc<RwLock<McpManager>>,
    server_name: &str,
    server_config: &McpServerConfig,
    registrar: Option<&dyn ToolRegistrar>,
) -> (usize, Option<String>) {
    let mgr = manager.read().await;
    if let Err(e) = mgr.connect(server_name, server_config).await {
        return (0, Some(format!("{:#}", e)));
    }
    let tools = mgr.all_tools().await;
    let tool_count = tools.iter().filter(|(s, _)| s == server_name).count();
    drop(mgr);

    if let Some(registrar) = registrar {
        // A disable saved while this enable's connect was in flight must not
        // be undone by the registration: re-read the saved flag and skip the
        // registration when it is no longer enabled. (Greptile 4817607173)
        if saved_flag_enabled(server_name).unwrap_or(true) {
            run_exclusive(server_name, async {
                let mcp_tools =
                    super::create_mcp_tools_for_server(Arc::clone(manager), server_name).await;
                for (name, tool) in mcp_tools {
                    registrar.register_tool(name, tool).await;
                }
            })
            .await;
        }
    }

    (tool_count, None)
}

/// Saved enabled state for `server_name` in global `~/.jcode/mcp.json`, so a
/// connect that started before a later disable can drop its registration
/// work. `None` keeps the current behavior when the file cannot be read.
fn saved_flag_enabled(server_name: &str) -> Option<bool> {
    let jcode_dir = crate::storage::jcode_dir().ok()?;
    let disk = McpConfig::load_from_file(&jcode_dir.join("mcp.json")).ok()?;
    disk.servers
        .get(server_name)
        .map(|server| server.is_enabled())
}

/// Serialize registry work per server: a disable's unregister must not run
/// while the enable's register is still in flight, and a stale enable must
/// not re-register after the disable's unregister. (Greptile 4817607173)
async fn run_exclusive<F>(server_name: &str, future: F)
where
    F: Future<Output = ()>,
{
    static SLOTS: std::sync::OnceLock<
        tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    > = std::sync::OnceLock::new();
    let map = SLOTS.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()));
    let mut slots = map.lock().await;
    let slot = slots
        .entry(server_name.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    drop(slots);
    let _guard = slot.lock().await;
    future.await;
}

#[cfg(test)]
#[path = "mcp_toggle_tests.rs"]
mod mcp_toggle_tests;

/// Register tool proxies for a server that is already connected (e.g. it was
/// reached via `mcp_call` while disabled). Returns the server's tool count;
/// registration is skipped when the server is no longer connected, which is
/// reported as an error for the enable flow.
pub async fn register_connected_tools(
    manager: &Arc<RwLock<McpManager>>,
    server_name: &str,
    registrar: Option<&dyn ToolRegistrar>,
) -> (usize, Option<String>) {
    let mgr = manager.read().await;
    if !mgr
        .connected_servers()
        .await
        .iter()
        .any(|name| name == server_name)
    {
        return (
            0,
            Some(format!("server '{server_name}' is no longer connected")),
        );
    }
    let tools = mgr.tools_for_server(server_name).await;
    let tool_count = tools.len();
    drop(mgr);

    if let Some(registrar) = registrar {
        // Same stale-enable guard as the connect path: the saved flag is
        // authoritative once the toggle has persisted. (Greptile 4817607173)
        if saved_flag_enabled(server_name).unwrap_or(true) {
            run_exclusive(server_name, async {
                let mcp_tools =
                    super::create_mcp_tools_for_server(Arc::clone(manager), server_name).await;
                for (name, tool) in mcp_tools {
                    registrar.register_tool(name, tool).await;
                }
            })
            .await;
        }
    }

    (tool_count, None)
}

/// Disconnect the (just disabled) server and unregister its tool proxies from
/// the optional registrar. Connection errors are logged, not returned: the
/// flag flip already succeeded and the config no longer spawns the server.
pub async fn disconnect_and_unregister(
    manager: &Arc<RwLock<McpManager>>,
    server_name: &str,
    registrar: Option<&dyn ToolRegistrar>,
) {
    let mgr = manager.read().await;
    let connected = mgr.connected_servers().await;
    if connected.iter().any(|name| name == server_name)
        && let Err(error) = mgr.disconnect(server_name).await
    {
        crate::logging::event_error(
            "mcp_toggle_disconnect_failed",
            vec![
                ("server", server_name.to_string()),
                ("error", error.to_string()),
            ],
        );
    }
    drop(mgr);

    if let Some(registrar) = registrar {
        // Exact MCP identity, not the lossy `mcp__<server>__` prefix:
        // hashed dispatch names do not carry that prefix and a server name
        // containing `__` could match another server's tools.
        // (Greptile 4817607193)
        run_exclusive(server_name, async {
            registrar.unregister_tools_for(server_name).await;
        })
        .await;
    }
}
