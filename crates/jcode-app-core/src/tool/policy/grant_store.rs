//! Purpose: Persist human-approved tool grants at a caller-supplied path with expiry, one-use consumption and revocation.
//! Invariants: Mutations are locked read-modify-write transactions published by atomic rename; corrupt or unknown stores fail closed without backup resurrection; grants never exceed the session ceiling.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/grant_store.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/session.rs
//! ├── crates/jcode-base/src/id.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: libc [runtime]
//! ├── external: serde [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: sha2 [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/policy/grant_store.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/guard_tests.rs
//! └── crates/jcode-app-core/src/tool/policy/mod.rs

use super::PolicyGrant;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GrantLifetime {
    /// Consumed by the first matching admission.
    OneUse,
    /// Valid for one session until revoked or expired.
    Session,
    /// Valid across sessions until revoked or expired.
    Persistent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredGrant {
    pub(crate) id: String,
    /// `None` only for persistent grants.
    pub(crate) session_id: Option<String>,
    pub(crate) tool: String,
    /// Exact canonical-argument binding. `None` admits any arguments.
    pub(crate) arguments_digest: Option<String>,
    pub(crate) lifetime: GrantLifetime,
    /// Authenticated human principal. Never derived from model output.
    pub(crate) actor: String,
    pub(crate) provenance: String,
    pub(crate) issued_at: u64,
    pub(crate) expires_at: Option<u64>,
}

/// Host-supplied approval. The caller must authenticate `actor`; model
/// justification text is not an actor and cannot create a request.
pub(crate) struct GrantRequest<'a> {
    pub(crate) session_id: Option<&'a str>,
    pub(crate) tool: &'a str,
    pub(crate) arguments: Option<&'a Value>,
    pub(crate) lifetime: GrantLifetime,
    pub(crate) actor: &'a str,
    pub(crate) provenance: &'a str,
    pub(crate) ttl_secs: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
struct GrantFile {
    version: u32,
    grants: Vec<StoredGrant>,
}

/// File-backed grant store at a caller-supplied path. Every mutation is a
/// locked read-modify-write published by atomic rename. A missing file is
/// empty; a corrupt or unknown-version file is an error, never an allow,
/// and is not silently replaced from a backup that may hold consumed grants.
pub(crate) struct GrantStore {
    path: PathBuf,
}

impl GrantStore {
    pub(crate) fn open(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Persist an approval. It can only attenuate: a tool outside the current
    /// session ceiling is refused here and rechecked again at consumption.
    pub(crate) fn issue(
        &self,
        request: GrantRequest<'_>,
        ceiling: Option<&PolicyGrant>,
        now: u64,
    ) -> Result<StoredGrant> {
        anyhow::ensure!(!request.actor.trim().is_empty(), "grant requires an actor");
        anyhow::ensure!(!request.tool.is_empty(), "grant requires a tool");
        anyhow::ensure!(
            request.session_id.is_some() || request.lifetime == GrantLifetime::Persistent,
            "one-use and session grants require a session"
        );
        anyhow::ensure!(
            ceiling.is_none_or(|ceiling| ceiling.allows(request.tool)),
            "grant for '{}' exceeds the session ceiling",
            request.tool
        );
        let grant = StoredGrant {
            id: crate::id::new_id("grant"),
            session_id: request.session_id.map(str::to_string),
            tool: request.tool.to_string(),
            arguments_digest: request.arguments.map(arguments_digest),
            lifetime: request.lifetime,
            actor: request.actor.to_string(),
            provenance: request.provenance.to_string(),
            issued_at: now,
            expires_at: request.ttl_secs.map(|ttl| now.saturating_add(ttl)),
        };
        self.transact(now, |grants| {
            grants.push(grant.clone());
            true
        })?;
        Ok(grant)
    }

    /// Find a live grant for these final arguments. A one-use grant is removed
    /// and durably persisted before it is returned, so it cannot be replayed.
    pub(crate) fn consume(
        &self,
        session_id: &str,
        tool: &str,
        arguments: &Value,
        ceiling: Option<&PolicyGrant>,
        now: u64,
    ) -> Result<Option<StoredGrant>> {
        if ceiling.is_some_and(|ceiling| !ceiling.allows(tool)) {
            return Ok(None);
        }
        let digest = arguments_digest(arguments);
        let mut found = None;
        self.transact(now, |grants| {
            let Some(index) = grants.iter().position(|grant| {
                grant.tool == tool
                    && grant
                        .session_id
                        .as_deref()
                        .is_none_or(|session| session == session_id)
                    && grant
                        .arguments_digest
                        .as_ref()
                        .is_none_or(|bound| *bound == digest)
            }) else {
                return false;
            };
            if grants[index].lifetime == GrantLifetime::OneUse {
                found = Some(grants.remove(index));
                true
            } else {
                found = Some(grants[index].clone());
                false
            }
        })?;
        Ok(found)
    }

    pub(crate) fn revoke(&self, id: &str, now: u64) -> Result<bool> {
        let mut removed = false;
        self.transact(now, |grants| {
            let before = grants.len();
            grants.retain(|grant| grant.id != id);
            removed = grants.len() != before;
            removed
        })?;
        Ok(removed)
    }

    /// End every one-use and session grant bound to `session_id`.
    pub(crate) fn revoke_session(&self, session_id: &str, now: u64) -> Result<usize> {
        let mut removed = 0;
        self.transact(now, |grants| {
            let before = grants.len();
            grants.retain(|grant| grant.session_id.as_deref() != Some(session_id));
            removed = before - grants.len();
            removed > 0
        })?;
        Ok(removed)
    }

    pub(crate) fn active(&self, now: u64) -> Result<Vec<StoredGrant>> {
        let mut active = Vec::new();
        self.transact(now, |grants| {
            active = grants.clone();
            false
        })?;
        Ok(active)
    }

    /// Locked transaction. Expired grants are dropped before `change` sees the
    /// list; the file is rewritten when `change` returns true or expiry pruned.
    fn transact(&self, now: u64, change: impl FnOnce(&mut Vec<StoredGrant>) -> bool) -> Result<()> {
        let _lock = StoreLock::acquire(&self.path)?;
        let mut file = self.load()?;
        let before = file.grants.len();
        file.grants
            .retain(|grant| grant.expires_at.is_none_or(|expires| now < expires));
        let pruned = file.grants.len() != before;
        if change(&mut file.grants) || pruned {
            file.version = VERSION;
            crate::storage::write_json_secret(&self.path, &file)
                .with_context(|| format!("write grant store {}", self.path.display()))?;
        }
        Ok(())
    }

    fn load(&self) -> Result<GrantFile> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(GrantFile::default());
            }
            Err(error) => return Err(error).context("read grant store"),
        };
        let file: GrantFile = serde_json::from_slice(&bytes).context("corrupt grant store")?;
        anyhow::ensure!(
            file.version == VERSION,
            "unsupported grant store version {}",
            file.version
        );
        Ok(file)
    }
}

/// SHA-256 of JSON with object keys sorted, independent of key order.
pub(crate) fn arguments_digest(arguments: &Value) -> String {
    fn canonical(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key.clone(), canonical(value)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
            other => other.clone(),
        }
    }
    let bytes = serde_json::to_vec(&canonical(arguments)).unwrap_or_default();
    format!("{:x}", Sha256::digest(bytes))
}

/// Process-local mutex plus, on Unix, an exclusive `flock` on a sidecar file
/// so independent processes serialize their read-modify-write transactions.
struct StoreLock {
    _file: std::fs::File,
    _local: MutexGuard<'static, ()>,
}

impl StoreLock {
    fn acquire(path: &Path) -> Result<Self> {
        static LOCAL: Mutex<()> = Mutex::new(());
        let local = LOCAL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(parent) = path.parent() {
            crate::storage::ensure_dir(parent)?;
        }
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .context("open grant store lock")?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: flock on a descriptor this function owns; closing it releases the lock.
            while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return Err(error).context("lock grant store");
                }
            }
        }
        Ok(Self {
            _file: file,
            _local: local,
        })
    }
}

#[cfg(test)]
#[path = "grant_store_tests.rs"]
mod tests;
