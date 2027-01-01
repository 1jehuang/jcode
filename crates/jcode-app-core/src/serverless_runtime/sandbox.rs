//! The agent runs on the gateway with or without a workspace. Only an explicit
//! env sandbox call on a verified turn may contact the execution broker.
use super::*;
use crate::tool::{Tool, ToolContext, ToolOutput, remote_exec::sandbox as worker};
use anyhow::{bail, ensure};
use async_trait::async_trait;
use jcode_serverless::gateway::MobileWorkspace;
use russh::keys::{Algorithm, PrivateKey};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, sleep, timeout};

mod env;
mod ssh;

// Release the transport one minute after the last completed call. The guest
// independently allows another 180s for reconnection, and enforces a 4h cap.
const IDLE: Duration = Duration::from_secs(60);
const START_LIMIT: Duration = Duration::from_secs(150);
const RETAIN_KEY: Duration = Duration::from_secs(360);

/// A direct chat has no client-provided system prompt. Use the embedded
/// instructions, never the gateway's project files, overlays or skill list.
pub(super) fn system_prompt(child: bool) -> String {
    let workspace = if child {
        "You share the coordinator's sandbox. If it disconnects, ask the coordinator to use the env tool with action=sandbox."
    } else {
        "Answer ordinary messages without starting a workspace. For public web research, use the available web search and webfetch tools directly. They need no sandbox or computer. For work needing the user's computer, checkout or local changes, check env action=list. An owner-enrolled computer is already authorized: select it with action=switch and its listed name for this turn, without asking for permission or a share command. Other shares require a user request. A device gives full local shell access. For isolated or self-contained work use action=sandbox. Device files are not copied. Never substitute a machine for a requested device or sandbox. Switch separately, not in a batch, and check the result before using workspace tools. Swarm workers do not inherit a shared laptop."
    };
    format!(
        "{}\n\n## Mobile Cloud\n\n{workspace}",
        crate::prompt::DEFAULT_SYSTEM_PROMPT.trim()
    )
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

#[async_trait]
trait Connector: Send + Sync {
    async fn open(
        &self,
        workspace: &MobileWorkspace,
        key: Arc<PrivateKey>,
    ) -> Result<(Box<dyn Stream>, [u8; 32], std::net::Ipv4Addr)>;
}

/// The broker leases at account granularity. Chats use independent channels
/// and working directories but the same short-lived in-memory device identity.
struct Account {
    key: Arc<PrivateKey>,
    startup: tokio::sync::Mutex<()>,
    slots: Arc<tokio::sync::Semaphore>,
    last_release: Mutex<Instant>,
}

struct Lease(Arc<Account>);
impl Drop for Lease {
    fn drop(&mut self) {
        *self
            .0
            .last_release
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }
}

pub(super) struct Pool {
    pub(super) devices: Arc<remote_exec::mobile_device::Pool>,
    accounts: Mutex<HashMap<TenantId, Arc<Account>>>,
    connector: Arc<dyn Connector>,
    idle: Duration,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            accounts: Mutex::default(),
            devices: Default::default(),
            connector: Arc::new(ssh::Guest),
            idle: IDLE,
        }
    }
}

impl Pool {
    fn lease(self: &Arc<Self>, tenant: &TenantId) -> Result<Lease> {
        let mut accounts = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(account) = accounts.get(tenant) {
            return Ok(Lease(account.clone()));
        }
        let key = PrivateKey::random(&mut rand10::rng(), Algorithm::Ed25519)
            .context("Could not prepare sandbox identity")?;
        let account = Arc::new(Account {
            key: Arc::new(key),
            startup: Default::default(),
            // Leave headroom under the guest's twelve-connection ceiling.
            slots: Arc::new(tokio::sync::Semaphore::new(8)),
            last_release: Mutex::new(Instant::now()),
        });
        accounts.insert(tenant.clone(), account.clone());
        // Preserve a key through a cancelled start or a guest's disconnect
        // grace. Never cache the bearer, vault grant, IP address or host pin.
        let pool = Arc::downgrade(self);
        let tenant = tenant.clone();
        tokio::spawn(async move {
            loop {
                sleep(RETAIN_KEY).await;
                let Some(pool) = pool.upgrade() else { return };
                let mut accounts = pool.accounts.lock().unwrap_or_else(|e| e.into_inner());
                let Some(entry) = accounts.get(&tenant) else {
                    return;
                };
                if Arc::strong_count(entry) == 1
                    && entry
                        .last_release
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .elapsed()
                        >= RETAIN_KEY
                {
                    accounts.remove(&tenant);
                    return;
                }
            }
        });
        Ok(Lease(account))
    }

    async fn start(self: &Arc<Self>, workspace: &MobileWorkspace) -> Result<()> {
        ensure!(
            workspace.is_live(),
            "Sandbox authorization expired. Start a new turn."
        );
        if worker::reuse(workspace.session()) {
            return Ok(());
        }
        let lease = self.lease(workspace.tenant())?;
        let account = lease.0.clone();
        let _start = account.startup.lock().await;
        ensure!(
            workspace.is_live(),
            "Sandbox authorization expired. Start a new turn."
        );
        if worker::reuse(workspace.session()) {
            return Ok(());
        }
        let permit =
            account.slots.clone().try_acquire_owned().context(
                "All sandbox connections are busy. Wait for a workspace to become idle.",
            )?;
        let (stream, id, address) = self.connector.open(workspace, account.key.clone()).await?;
        worker::attach(
            workspace.session().to_owned(),
            workspace.directory().into(),
            worker::Guest {
                id,
                github: Some(workspace.github_guest(address)),
            },
            stream,
            self.idle,
            (lease, permit),
        )
        .await
        .map_err(|_| anyhow::anyhow!("Sandbox worker did not become ready. No command was run."))
    }
}

#[cfg(test)]
mod tests;
