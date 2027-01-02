//! Cross-daemon coordination for background **discovery**, not tool calls.
//! A serverless terminal has its own daemon. Even a completely cold launch
//! storm needs only one tools/list handshake per shared stdio configuration.

use super::{McpManager, McpSchemaCache, McpServerConfig, McpToolDef, fingerprint_config};
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{File, TryLockError};
use std::time::{Duration, SystemTime};

const FAILED_PROBE_COOLDOWN: Duration = Duration::from_secs(5 * 60);

fn open_probe(name: &str, config: &McpServerConfig) -> Result<File> {
    let dir = crate::storage::jcode_dir()?.join("mcp-discovery");
    crate::storage::ensure_dir(&dir)?;
    // Never use server names, arguments or environment values as paths.
    let mut key = Sha256::new();
    key.update(name.as_bytes());
    key.update([0]);
    key.update(fingerprint_config(config));
    let mut options = File::options();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    Ok(options.open(dir.join(format!("{:x}.lock", key.finalize())))?)
}

async fn acquire(file: &File) -> std::io::Result<()> {
    let mut delay = Duration::from_millis(25);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(1));
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

impl McpManager {
    /// Return a catalog for registration. The regular connect and call paths
    /// deliberately bypass the probe lock and its failure cooldown.
    pub async fn discover_tools(
        &self,
        name: &str,
        config: &McpServerConfig,
    ) -> Result<Vec<McpToolDef>> {
        if !config.shared || !config.is_stdio() {
            return self.connect_and_cache(name, config).await;
        }
        // An unwritable home disables this optimization, not the user's tools.
        let Ok(file) = open_probe(name, config) else {
            return self.connect_and_cache(name, config).await;
        };
        let deadline = super::request_timeout_for(config)
            .saturating_mul(2)
            .saturating_add(Duration::from_secs(1));
        if tokio::time::timeout(deadline, acquire(&file))
            .await
            .context("Timed out waiting for MCP discovery in another daemon")?
            .is_err()
        {
            return self.connect_and_cache(name, config).await;
        }
        // The winner commits the cache before releasing the lock. If it dies
        // the OS releases the lock and the next waiter takes over the probe.
        let cache = McpSchemaCache::load();
        if cache.can_defer(name, config)
            && let Some(tools) = cache.tools_for(name, config)
        {
            return Ok(tools.to_vec());
        }
        // A nonempty lock file marks a recent failed handshake (e.g. an OAuth
        // wrapper waiting for login). Never persist server error text.
        if file.metadata().is_ok_and(|meta| {
            meta.len() != 0
                && meta
                    .modified()
                    .is_ok_and(|time| time.elapsed().is_ok_and(|age| age < FAILED_PROBE_COOLDOWN))
        }) {
            anyhow::bail!("Recent MCP discovery failed; use mcp action=connect to retry now");
        }
        let result = self.connect_and_cache(name, config).await;
        if let Err(error) = file
            .set_len(u64::from(result.is_err()))
            .and_then(|_| file.set_modified(SystemTime::now()))
        {
            crate::logging::warn(&format!("MCP: cannot update discovery cooldown: {error}"));
        }
        result
    }

    async fn connect_and_cache(
        &self,
        name: &str,
        config: &McpServerConfig,
    ) -> Result<Vec<McpToolDef>> {
        self.connect(name, config).await?;
        let tools = self
            .server_tools(name)
            .await
            .context("MCP connection closed during discovery")?;
        let channel = self.is_channel_server(name).await;
        McpSchemaCache::sync_server_with_channel(name, config, &tools, channel);
        Ok(tools)
    }
}
