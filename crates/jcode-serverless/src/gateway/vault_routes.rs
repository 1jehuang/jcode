//! Credential uploads replace a whole tenant snapshot. Reject a competing
//! sign-in before it can evict an identity in use by a live native tool loop.
//! All gateway generations share the tenant store, not a process-local mutex.

use super::{AuthExchangeRequest, now_unix_s};
use crate::TenantStore;
use anyhow::{Result, ensure};
use jcode_provider_core::VaultAccountRoute;
use sha2::{Digest, Sha256};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::{File, TryLockError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DIRECTORY: &str = "routing/live-accounts-v1";
const GATE: &str = "import.lock";
// A legacy primary has no provable identity. No snapshot can safely replace
// it until the turn ends, but read-only grant renewals are still allowed.
const LEGACY: &str = "legacy";

/// Native inference and import admission must agree even for older clients
/// that can send the access credential but not the refresh metadata.
pub fn account_oauth_mode(provider: &str, account_key: &str) -> Result<bool> {
    match (provider, account_key) {
        ("anthropic", "anthropic-api") | ("openai", "openai-api") => Ok(false),
        ("anthropic", key) if key == "claude" || key.starts_with("claude:") => Ok(true),
        ("openai", key) if key == "openai" || key.starts_with("openai:") => Ok(true),
        _ => anyhow::bail!("unsupported credential identity in vault routing manifest"),
    }
}

// Slot numbers, priorities, token bytes and health are deliberately absent.
fn identity(route: &VaultAccountRoute) -> String {
    let mut hash = Sha256::new();
    hash.update((route.provider.len() as u64).to_be_bytes());
    hash.update(&route.provider);
    hash.update(&route.account_key);
    hex::encode(hash.finalize())
}

// Closing a file is not enough while a forked child still holds the same
// open file description. As with the session lease, release explicitly when
// the transaction ends or the last worker drops its shared reservations.
#[derive(Debug)]
struct VaultLock(File);

impl Drop for VaultLock {
    fn drop(&mut self) {
        if let Err(error) = self.0.unlock() {
            super::oplog::log(format!("vault route unlock failed: {error}"));
        }
    }
}

// Shared through credential resolution (including OAuth rotation), exclusive
// from checking an upload through the proxy's commit. No blocking lock waits
// on Tokio threads and no detached acquisition on cancellation.
async fn gate(store: &TenantStore, writer: bool) -> Result<VaultLock> {
    let file = store.scoped_lock_file(format!("{DIRECTORY}/{GATE}"))?;
    acquire(file, writer).await
}

impl TenantStore {
    /// Serialize read-modify-replace across generations, independently of
    /// import and session ownership. The JSON inode changes on every save.
    /// Only synchronous metadata work belongs inside this operation.
    pub async fn with_account_health<T>(
        &self,
        writer: bool,
        op: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let file = self.scoped_lock_file("routing/account-health-v1.lock")?;
        let _lease = acquire(file, writer).await?;
        op()
    }
}

async fn acquire(file: File, writer: bool) -> Result<VaultLock> {
    let mut delay = Duration::from_millis(2);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let result = if writer {
                file.try_lock()
            } else {
                file.try_lock_shared()
            };
            match result {
                Ok(()) => return Ok(VaultLock(file)),
                Err(TryLockError::Error(error)) => return Err(error.into()),
                Err(TryLockError::WouldBlock) => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_millis(50));
                }
            }
        }
    })
    .await?
}

/// One set per turn, shared with its workers, never cached in tenant health.
#[derive(Clone, Debug, Default)]
pub struct LiveVaultRoutes {
    store: Option<TenantStore>,
    held: Arc<Mutex<HashMap<String, VaultLock>>>,
}

/// A short read transaction. Never retain this guard through model I/O.
pub struct CredentialRead<'a> {
    routes: &'a LiveVaultRoutes,
    _gate: Option<VaultLock>,
}

impl CredentialRead<'_> {
    /// Only reserve after the credential matched the manifest revision. A
    /// stale lookup must not pin an account that has already been removed.
    pub fn reserve(&self, route: Option<&VaultAccountRoute>) -> Result<()> {
        self.hold(route.map(identity).unwrap_or_else(|| LEGACY.to_owned()))
    }

    fn hold(&self, key: String) -> Result<()> {
        let Some(store) = &self.routes.store else {
            return Ok(());
        };
        ensure!(
            key == LEGACY || is_digest(&key),
            "invalid vault route marker"
        );
        let mut held = self.routes.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Entry::Vacant(entry) = held.entry(key) {
            let file = store.scoped_lock_file(format!("{DIRECTORY}/{}", entry.key()))?;
            file.try_lock_shared()?;
            entry.insert(VaultLock(file));
        }
        Ok(())
    }
}

fn is_digest(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

// A tiny durable reservation, not a second copy of the turn. The old gateway
// can exit before the new one admits the receipt. Never persist token bytes.
#[derive(serde::Serialize, serde::Deserialize)]
struct Bridge {
    expires: u64,
    keys: Vec<String>,
}

fn bridge_path(token: &str) -> String {
    format!("{DIRECTORY}/pending-{:x}", Sha256::digest(token.as_bytes()))
}

impl LiveVaultRoutes {
    pub(crate) fn hosted(store: &TenantStore) -> Self {
        Self {
            store: Some(store.clone()),
            ..Self::default()
        }
    }

    pub async fn read(&self) -> Result<CredentialRead<'_>> {
        let guard = match &self.store {
            Some(store) => Some(gate(store, false).await?),
            None => None,
        };
        Ok(CredentialRead {
            routes: self,
            _gate: guard,
        })
    }

    pub(super) async fn bridge(&self, token: &str, expires: u64) -> Result<bool> {
        let Some(store) = &self.store else {
            return Ok(false);
        };
        let keys: Vec<_> = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        if keys.is_empty() {
            return Ok(false);
        }
        let _read = self.read().await?;
        store.replace_scoped(
            bridge_path(token),
            &serde_json::to_vec(&Bridge { expires, keys })?,
        )?;
        Ok(true)
    }

    /// Called only after authenticating the receipt under the session lease.
    /// Pin before consuming it, even if admission subsequently takes minutes.
    pub(super) async fn reclaim(
        &self,
        token: &str,
        expires: u64,
        consume: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing hosted route store"))?;
        let read = self.read().await?;
        let path = bridge_path(token);
        let bridge: Bridge = serde_json::from_slice(&store.read_scoped(&path)?)?;
        ensure!(
            bridge.expires == expires && expires >= now_unix_s() && !bridge.keys.is_empty(),
            "invalid handoff reservation"
        );
        for key in bridge.keys {
            read.hold(key)?;
        }
        consume()?;
        // A failed cleanup can only delay a conflicting upload until expiry.
        if let Err(error) = store.remove_scoped(path) {
            super::oplog::log(format!("handoff reservation cleanup failed: {error}"));
        }
        Ok(())
    }
}

fn markers(store: &TenantStore) -> Result<Vec<String>> {
    let mut names = Vec::new();
    #[cfg(unix)]
    {
        let dir = store.pinned_directory(&store.resolve(DIRECTORY)?, false)?;
        for entry in rustix::fs::Dir::read_from(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_str()?;
            if !matches!(name, "." | ".." | GATE) {
                names.push(name.to_owned());
            }
        }
    }
    #[cfg(not(unix))]
    for entry in std::fs::read_dir(store.resolve(DIRECTORY)?)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid marker"))?;
        if name != GATE {
            names.push(name);
        }
    }
    Ok(names)
}

/// Only the private proxy knows which slots can safely move. Retain the same
/// exclusive gate from the marker scan through the proxy's final receipt.
pub(super) struct ImportGuard<'a> {
    _gate: VaultLock,
    pub(super) live_oauth: Vec<&'a VaultAccountRoute>,
}

/// `None` means the snapshot would remove or alias a live identity. Do not
/// merge stale credentials or grant consent. Leave the old vault intact.
pub(super) async fn begin_import<'a>(
    store: &TenantStore,
    request: &'a AuthExchangeRequest,
) -> Result<Option<ImportGuard<'a>>> {
    let guard = gate(store, true).await?;
    let mut live = HashSet::new();
    for name in markers(store)? {
        let path = format!("{DIRECTORY}/{name}");
        if name.strip_prefix("pending-").is_some_and(is_digest) {
            let bridge: Bridge = serde_json::from_slice(&store.read_scoped(&path)?)?;
            if bridge.expires < now_unix_s() {
                store.remove_scoped(path)?;
            } else {
                live.extend(bridge.keys);
            }
            continue;
        }
        // Ignore uncommitted temporary files left by an interrupted atomic rename.
        if name.starts_with(".snapshot-") {
            continue;
        }
        ensure!(
            name == LEGACY || is_digest(&name),
            "invalid vault route marker"
        );
        let file = store.scoped_lock_file(&path)?;
        match file.try_lock() {
            Err(TryLockError::WouldBlock) => {
                live.insert(name);
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
            // The gate excludes new readers until after import, so unlinking
            // an unused marker cannot split a lock across different inodes.
            Ok(()) => store.remove_scoped(path)?,
        }
    }
    let mut identities = HashMap::new();
    if let Some(manifest) = &request.routing {
        for route in &manifest.routes {
            identities
                .entry(identity(route))
                .and_modify(|r| *r = None)
                .or_insert(Some(route));
        }
    }
    let mut live_oauth = Vec::new();
    for key in live {
        let Some(Some(route)) = identities.remove(&key) else {
            return Ok(None);
        };
        // Do not let the upload itself decide whether a stored login needs
        // protection. A stale client may omit even a single slot's metadata.
        if request.oauth_credentials.contains_key(&route.slot)
            || (matches!(route.provider.as_str(), "openai" | "anthropic")
                && account_oauth_mode(&route.provider, &route.account_key)?)
        {
            live_oauth.push(route);
        }
    }
    Ok(Some(ImportGuard {
        _gate: guard,
        live_oauth,
    }))
}

#[cfg(test)]
#[path = "vault_routes_tests.rs"]
mod tests;
