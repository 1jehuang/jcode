//! Purpose: Export and validate flat digest bundles before importing local owner mutations.
//! Invariants: Bundles exclude grants and reject unsafe names, symlinks, undeclared members and digest mismatches.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/transfer.rs
//! ├── crates/jcode-base/src/artifacts/blobs.rs
//! ├── crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/artifacts/schema.rs
//! ├── external: anyhow [runtime]
//! ├── external: serde [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: std [runtime]
//! └── external: tempfile [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/artifacts/transfer.rs
//! └── crates/jcode-base/src/artifacts/mod.rs
use super::{LocalPrincipal, Repository, blobs, schema::*};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferManifest {
    pub schema: u32,
    pub revision_id: String,
    pub revision: Revision,
}
impl TransferManifest {
    pub fn validate(&self) -> Result<()> {
        if self.schema != SCHEMA {
            bail!("unsupported transfer schema");
        }
        self.revision.validate()?;
        if self.revision.id()? != self.revision_id {
            bail!("transfer revision digest mismatch");
        }
        Ok(())
    }
}

impl Repository {
    /// Export to a new directory. No ambient files or linked paths are traversed.
    pub fn export_bundle(
        &self,
        principal: &LocalPrincipal,
        revision_id: &str,
        destination: &Path,
    ) -> Result<TransferManifest> {
        let revision = self.revision(principal, revision_id)?;
        let manifest = TransferManifest {
            schema: SCHEMA,
            revision_id: revision_id.into(),
            revision,
        };
        manifest.validate()?;
        let parent = destination
            .parent()
            .ok_or_else(|| anyhow::anyhow!("missing bundle parent"))?;
        blobs::directory(parent)?;
        if destination.symlink_metadata().is_ok() {
            bail!("bundle destination exists");
        }
        let staging = tempfile::tempdir_in(parent)?;
        let directory = staging.path().join("blobs");
        fs::create_dir(&directory)?;
        for reference in
            std::iter::once(&manifest.revision.content).chain(manifest.revision.assets.values())
        {
            let bytes = self.read_blob(principal, revision_id, reference)?;
            blobs::put(&directory, &bytes, &reference.mime)?;
        }
        blobs::atomic(
            &staging.path().join("manifest.json"),
            &serde_json::to_vec(&manifest)?,
        )?;
        // rename is the visibility boundary, never expose a partial manifest.
        fs::rename(staging.path(), destination)?;
        blobs::sync_directory(parent)?;
        Ok(manifest)
    }
    /// Import bytes as a new local owner mutation. Source ownership/provenance is
    /// recorded in the manifest but cannot grant authority in this repository.
    pub fn import_bundle(
        &self,
        principal: &LocalPrincipal,
        source: &Path,
        artifact: &str,
        expected: Option<String>,
        operation_id: &str,
    ) -> Result<Receipt> {
        let (manifest, payloads) = validate_bundle(source)?;
        for (reference, bytes) in payloads {
            self.put_blob(principal, &bytes, &reference.mime)?;
        }
        let revision = manifest.revision;
        self.mutate(
            principal,
            Mutation {
                artifact: artifact.into(),
                expected,
                operation_id: operation_id.into(),
                title: revision.title,
                kind: revision.kind,
                content: revision.content,
                assets: revision.assets,
                legacy_identity: revision.legacy_identity,
            },
        )
    }
}

type Payloads = Vec<(BlobRef, Vec<u8>)>;
/// Validate everything before writing any destination object. Flat digest paths
/// exclude traversal, symlinks, special files and undeclared archive members.
fn validate_bundle(source: &Path) -> Result<(TransferManifest, Payloads)> {
    let metadata = fs::symlink_metadata(source)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        bail!("unsafe bundle root");
    }
    exact_entries(source, &["manifest.json".into(), "blobs".into()].into())?;
    let manifest: TransferManifest =
        serde_json::from_slice(&blobs::read(&source.join("manifest.json"), 128 * 1024)?)?;
    manifest.validate()?;
    let directory = source.join("blobs");
    let metadata = fs::symlink_metadata(&directory)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        bail!("unsafe bundle blob directory");
    }
    let mut references = BTreeMap::new();
    for reference in
        std::iter::once(&manifest.revision.content).chain(manifest.revision.assets.values())
    {
        if let Some(previous) = references.insert(reference.digest.clone(), reference.clone()) {
            if previous.bytes != reference.bytes {
                bail!("inconsistent repeated digest");
            }
        }
    }
    exact_entries(&directory, &references.keys().cloned().collect())?;
    let mut payloads = Vec::new();
    for reference in references.into_values() {
        let bytes = blobs::verify(&directory, &reference)?;
        payloads.push((reference, bytes));
    }
    Ok((manifest, payloads))
}
fn exact_entries(directory: &Path, expected: &BTreeSet<String>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for entry in fs::read_dir(directory)? {
        if seen.len() >= MAX_ASSETS + 2 {
            bail!("bundle entry limit exceeded");
        }
        let entry = entry?;
        if entry.file_type()?.is_symlink() {
            bail!("bundle symlink rejected");
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid bundle filename"))?;
        if !expected.contains(&name) {
            bail!("undeclared bundle member");
        }
        seen.insert(name);
    }
    if &seen != expected {
        bail!("missing bundle member");
    }
    Ok(())
}
