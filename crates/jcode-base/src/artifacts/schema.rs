//! Purpose: Validate local artifact manifests, mutation payloads and immutable identities.
//! Invariants: Schema, MIME, digests, names and aggregate sizes are checked before commit.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/schema.rs
//! ├── external: anyhow [runtime]
//! ├── external: hex [runtime]
//! ├── external: serde [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: sha2 [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/artifacts/schema.rs
//! ├── crates/jcode-base/src/artifacts/blobs.rs
//! ├── crates/jcode-base/src/artifacts/migration.rs
//! ├── crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/artifacts/ports.rs
//! ├── crates/jcode-base/src/artifacts/recovery.rs
//! ├── crates/jcode-base/src/artifacts/repository.rs
//! └── crates/jcode-base/src/artifacts/transfer.rs
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const SCHEMA: u32 = 1;
pub const MAX_BLOB_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_ASSETS: usize = 64;
pub const MAX_INDEX_BYTES: u64 = 64 * 1024 * 1024;

pub fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn valid_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("invalid opaque identity");
    }
    Ok(())
}
pub(crate) fn valid_digest(value: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        bail!("invalid SHA-256 digest");
    }
    Ok(())
}
pub(crate) fn valid_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 160
        || name.starts_with('.')
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        bail!("unsafe bundle asset name");
    }
    Ok(())
}
pub(crate) fn valid_mime(mime: &str) -> Result<()> {
    if !matches!(
        mime,
        "text/markdown"
            | "application/pdf"
            | "application/vnd.jcode.applet+json"
            | "application/json"
            | "image/png"
            | "image/jpeg"
            | "image/webp"
            | "text/plain"
    ) {
        bail!("unsupported artifact MIME");
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BlobRef {
    pub digest: String,
    pub bytes: u64,
    pub mime: String,
}
impl BlobRef {
    pub fn validate(&self) -> Result<()> {
        valid_digest(&self.digest)?;
        valid_mime(&self.mime)?;
        if self.bytes > MAX_BLOB_BYTES as u64 {
            bail!("blob exceeds limit");
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Markdown,
    Pdf,
    Applet,
    Data,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub schema: u32,
    pub artifact: String,
    pub owner: String,
    pub parent: Option<String>,
    pub title: String,
    pub kind: Kind,
    pub content: BlobRef,
    pub assets: BTreeMap<String, BlobRef>,
    /// Local viewer identity only. Never a hosted URL or grant.
    pub legacy_identity: Option<String>,
}
impl Revision {
    pub fn id(&self) -> Result<String> {
        Ok(digest(&serde_json::to_vec(self)?))
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema != SCHEMA {
            bail!("unsupported artifact schema");
        }
        valid_id(&self.artifact)?;
        valid_id(&self.owner)?;
        if let Some(parent) = &self.parent {
            valid_digest(parent)?;
        }
        if self.title.len() > 1024
            || self
                .legacy_identity
                .as_ref()
                .is_some_and(|s| s.len() > 1024)
        {
            bail!("metadata exceeds limit");
        }
        let expected_mime = match self.kind {
            Kind::Markdown => "text/markdown",
            Kind::Pdf => "application/pdf",
            Kind::Applet => "application/vnd.jcode.applet+json",
            Kind::Data => "application/json",
        };
        if self.content.mime != expected_mime {
            bail!("artifact kind/MIME mismatch");
        }
        if self.assets.len() > MAX_ASSETS {
            bail!("too many assets");
        }
        self.content.validate()?;
        let mut total = self.content.bytes;
        for (name, asset) in &self.assets {
            valid_name(name)?;
            asset.validate()?;
            total = total
                .checked_add(asset.bytes)
                .ok_or_else(|| anyhow::anyhow!("size overflow"))?;
        }
        if total > MAX_TOTAL_BYTES as u64 {
            bail!("artifact exceeds aggregate limit");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mutation {
    pub artifact: String,
    pub expected: Option<String>,
    pub operation_id: String,
    pub title: String,
    pub kind: Kind,
    pub content: BlobRef,
    pub assets: BTreeMap<String, BlobRef>,
    pub legacy_identity: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub operation_id: String,
    pub request_digest: String,
    pub artifact: String,
    pub revision: String,
    pub owner: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Index {
    pub schema: u32,
    /// Owner principal -> hash of the local credential. Raw credentials never persist.
    pub principals: BTreeMap<String, String>,
    pub uploads: BTreeMap<String, Vec<String>>,
    pub heads: BTreeMap<String, String>,
    pub revisions: BTreeMap<String, Revision>,
    pub receipts: BTreeMap<String, Receipt>,
}
