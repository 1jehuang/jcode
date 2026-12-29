//! Stage and restore the fold ledger entries a moved session cites.
//!
//! Folded history references originals stored under the source machine's
//! `~/.jcode/folding` ledger, keyed by content address and guarded by an
//! owners index. Without these files the destination keeps shortened results
//! whose `fold_expand` refs resolve nowhere.

use super::copy_if_exists;
use crate::storage;
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const STAGE_DIR: &str = "folding";
const OWNERS_FILE: &str = "owners.json";

/// ref id -> sessions allowed to expand it, as stored on disk.
pub(super) type OwnersIndex = HashMap<String, HashSet<String>>;

fn load_owners(dir: &Path) -> OwnersIndex {
    let Ok(bytes) = std::fs::read(dir.join(OWNERS_FILE)) else {
        // Missing index or unreadable bytes mean no recorded grants; the
        // surrounding move fails loudly on real parse errors below.
        return OwnersIndex::new();
    };
    match serde_json::from_slice(&bytes) {
        Ok(owners) => owners,
        Err(error) => {
            crate::logging::warn(&format!(
                "unreadable fold owners index {}: {error}",
                dir.join(OWNERS_FILE).display()
            ));
            OwnersIndex::new()
        }
    }
}

/// Copy the originals and ownership records that `session_id` can expand.
/// Other sessions' ledger data never travels.
pub(super) fn stage_fold_state(session_id: &str, stage: &Path) -> Result<()> {
    let ledger = storage::jcode_dir()?.join("folding");
    if !ledger.is_dir() {
        return Ok(());
    }
    let owners = load_owners(&ledger);
    let refs: Vec<&String> = owners
        .iter()
        .filter(|(_, sessions)| sessions.contains(session_id))
        .map(|(ref_id, _)| ref_id)
        .collect();
    if refs.is_empty() {
        return Ok(());
    }
    let dir = stage.join(STAGE_DIR);
    std::fs::create_dir_all(&dir)?;
    let mut staged: OwnersIndex = HashMap::new();
    for ref_id in refs {
        copy_if_exists(&ledger.join(ref_id), &dir.join(ref_id))?;
        staged.insert(ref_id.clone(), owners[ref_id].clone());
    }
    let bytes = serde_json::to_vec(&staged).context("serialize staged fold owners")?;
    std::fs::write(dir.join(OWNERS_FILE), bytes)?;
    Ok(())
}

/// Merge staged ledger entries into this machine's folding directory.
/// Content addressing means an existing original is byte-identical, and
/// grants are additive: local sessions keep their access.
pub(super) fn install_fold_state(stage: &Path) -> Result<()> {
    let staged_dir = stage.join(STAGE_DIR);
    if !staged_dir.is_dir() {
        return Ok(());
    }
    let staged: OwnersIndex = match std::fs::read(staged_dir.join(OWNERS_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("parse {}", staged_dir.join(OWNERS_FILE).display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("read staged fold owners"),
    };
    if staged.is_empty() {
        return Ok(());
    }
    let ledger = storage::jcode_dir()?.join("folding");
    std::fs::create_dir_all(&ledger)?;
    for ref_id in staged.keys() {
        copy_if_exists(&staged_dir.join(ref_id), &ledger.join(ref_id))?;
    }
    let mut owners = load_owners(&ledger);
    for (ref_id, sessions) in staged {
        owners.entry(ref_id).or_default().extend(sessions);
    }
    let tmp = ledger.join(format!(".tmp-owners-move-{}", std::process::id()));
    let bytes = serde_json::to_vec(&owners).context("serialize merged fold owners")?;
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, ledger.join(OWNERS_FILE))?;
    Ok(())
}
