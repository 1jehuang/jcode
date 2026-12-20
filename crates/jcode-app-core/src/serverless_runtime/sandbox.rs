//! A capability carried by one verified phone turn, not a tool on the generic
//! gateway registry. Only an explicit env start can reach the execution broker.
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
        "You share the coordinator's sandbox. If it disconnects, ask the coordinator to use the env tool with action=start."
    } else {
        "Answer ordinary messages without starting a sandbox. Only when workspace access is necessary, explicitly call the env tool with action=start to start or reuse a sandbox before using files, shell, code search or workspace workers. Use action=list to check status without starting anything. Idle connections close automatically."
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
    ) -> Result<Box<dyn Stream>>;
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
    accounts: Mutex<HashMap<TenantId, Arc<Account>>>,
    connector: Arc<dyn Connector>,
    idle: Duration,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            accounts: Mutex::default(),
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
        if worker::reuse(workspace.session()) {
            return Ok(());
        }
        let lease = self.lease(workspace.tenant())?;
        let account = lease.0.clone();
        let _start = account.startup.lock().await;
        if worker::reuse(workspace.session()) {
            return Ok(());
        }
        let permit =
            account.slots.clone().try_acquire_owned().context(
                "All sandbox connections are busy. Wait for a workspace to become idle.",
            )?;
        let stream = self.connector.open(workspace, account.key.clone()).await?;
        worker::attach(
            workspace.session().to_owned(),
            workspace.directory().into(),
            stream,
            self.idle,
            (lease, permit),
        )
        .await
        .map_err(|_| anyhow::anyhow!("Sandbox worker did not become ready. No command was run."))
    }

    pub(super) async fn install(
        self: &Arc<Self>,
        registry: &Registry,
        workspace: &MobileWorkspace,
    ) {
        for name in registry.tool_names().await {
            if !worker::allowed(&name) {
                registry.unregister(&name).await;
            }
        }
        registry
            .register(
                "env".into(),
                Arc::new(CloudEnv {
                    pool: self.clone(),
                    workspace: workspace.clone(),
                }),
            )
            .await;
    }
}

struct CloudEnv {
    pool: Arc<Pool>,
    workspace: MobileWorkspace,
}

#[async_trait]
impl Tool for CloudEnv {
    fn name(&self) -> &str {
        "env"
    }
    fn description(&self) -> &str {
        "Cloud chat starts without a sandbox. list checks status without launching. Only when shell, files, code search or workspace workers are needed, explicitly use action=start to create or reuse the account sandbox. It disconnects automatically when idle. Never start one for ordinary conversation."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type":"object", "required":["action","intent"], "additionalProperties":false,
            "properties": { "action":{"type":"string", "enum":["list","start"]},
                "intent": crate::tool::intent_schema_property() }})
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let session = self.workspace.session();
        ensure!(session == ctx.session_id, "Cloud session changed");
        match input["action"].as_str() {
            Some("start") => {
                ensure!(
                    input.as_object().is_some_and(|o| o
                        .keys()
                        .all(|k| matches!(k.as_str(), "action" | "intent" | "name")))
                        && input
                            .get("name")
                            .is_none_or(|v| v.is_null() || v == "sandbox"),
                    "Use env action=start for the managed sandbox only."
                );
                timeout(START_LIMIT, self.pool.start(&self.workspace))
                    .await
                    .context("Sandbox startup timed out. Use env action=start to retry.")??;
            }
            Some("list") => {}
            _ => bail!("Use env action=list or action=start."),
        }
        if remote_exec::list_envs(session).iter().any(|e| e.online) {
            Ok(ToolOutput::new(format!(
                "Sandbox online (active). Workspace tools run there, cwd {}. Idle connections close automatically.",
                self.workspace.directory()
            )))
        } else {
            Ok(ToolOutput::new(worker::NO_ENV))
        }
    }
}

#[cfg(test)]
mod tests;
