//! Purpose: Record verified recovery inventories and reclaim only aged unreferenced local blobs.
//! Invariants: All committed revisions and durable upload grants pin their content against reclamation.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/recovery.rs
//! ├── crates/jcode-base/src/artifacts/blobs.rs
//! ├── crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/artifacts/schema.rs
//! ├── external: anyhow [runtime]
//! ├── external: serde [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/artifacts/recovery.rs
//! └── crates/jcode-base/src/artifacts/mod.rs
use super::{LocalPrincipal, Repository, schema::*};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    time::{Duration, SystemTime},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecoveryReceipt {
    pub schema: u32,
    pub revisions_verified: usize,
    pub retained: Vec<String>,
    pub removed: Vec<String>,
}
impl Repository {
    /// Keep every committed revision and every durable upload grant. Only
    /// unreferenced bytes older than the 24-hour crash recovery window qualify.
    /// No automatic startup deletion, and no following directory entries.
    pub fn recover(&self, principal: &LocalPrincipal, reclaim: bool) -> Result<RecoveryReceipt> {
        let _lock = self.lock()?;
        let index = self.load()?;
        Self::authorize(&index, principal)?;
        let mut pins = BTreeSet::new();
        for revision in index.revisions.values() {
            pins.insert(revision.content.digest.clone());
            pins.extend(revision.assets.values().map(|a| a.digest.clone()));
        }
        for grants in index.uploads.values() {
            pins.extend(grants.iter().cloned());
        }
        let mut receipt = RecoveryReceipt {
            schema: SCHEMA,
            revisions_verified: index.revisions.len(),
            retained: Vec::new(),
            removed: Vec::new(),
        };
        for entry in fs::read_dir(self.root.join("blobs"))? {
            if receipt.retained.len() + receipt.removed.len() >= 100_000 {
                bail!("recovery inventory limit exceeded");
            }
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid recovery member"))?;
            let meta = entry.metadata()?;
            if entry.file_type()?.is_symlink() || !meta.is_file() {
                bail!("unsafe recovery member");
            }
            let aged = SystemTime::now()
                .duration_since(meta.modified()?)
                .unwrap_or_default()
                >= Duration::from_secs(86400);
            if reclaim
                && aged
                && !pins.contains(&name)
                && (valid_digest(&name).is_ok() || name.starts_with(".tmp"))
            {
                fs::remove_file(entry.path())?;
                receipt.removed.push(name);
            } else {
                receipt.retained.push(name);
            }
        }
        super::blobs::sync_directory(&self.root.join("blobs"))?;
        // Persist the exact completed inventory as a diagnostic receipt. Never
        // rewrite the object index or grant authority during recovery.
        super::blobs::atomic(
            &self.root.join("recovery.json"),
            &serde_json::to_vec(&receipt)?,
        )?;
        Ok(receipt)
    }
}
