//! Purpose: Commit owner authorized immutable revisions, CAS heads and operation receipts atomically.
//! Invariants: Every operation authenticates the opaque local principal and staged blobs cannot be adopted by digest knowledge alone.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/repository.rs
//! ├── crates/jcode-base/src/artifacts/blobs.rs
//! ├── crates/jcode-base/src/artifacts/schema.rs
//! ├── external: anyhow [runtime]
//! ├── external: libc [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: std [runtime]
//! └── external: uuid [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/artifacts/repository.rs
//! └── crates/jcode-base/src/artifacts/mod.rs
use super::{blobs, schema::*};
use anyhow::{Result, bail};
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

/// Opaque authenticated handle. Identity is checked against this repository's
/// durable credential record on every operation, including replay and reads.
/// Hosts pass this handle directly, never deserialize a caller's claimed owner.
#[derive(Clone)]
pub struct LocalPrincipal {
    id: String,
    credential: String,
}
impl LocalPrincipal {
    pub fn id(&self) -> &str {
        &self.id
    }
}

#[derive(Clone)]
pub struct Repository {
    pub(super) root: PathBuf,
}
impl Repository {
    /// Synchronous filesystem service. Async hosts must use spawn_blocking.
    /// Explicit isolated path only. This does not read JCODE_HOME or settings.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        blobs::directory(root)?;
        blobs::directory(&root.join("blobs"))?;
        let repo = Self {
            root: fs::canonicalize(root)?,
        };
        let _lock = repo.lock()?;
        repo.load()?;
        Ok(repo)
    }
    /// Enrolment is a trusted local service operation, not an account login.
    /// A credential is returned once for the host to retain securely.
    pub fn enroll_local(&self) -> Result<(LocalPrincipal, String)> {
        let id = format!("local_{}", uuid::Uuid::new_v4().simple());
        let credential = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let _lock = self.lock()?;
        let mut index = self.load()?;
        index
            .principals
            .insert(id.clone(), digest(credential.as_bytes()));
        self.save(&index)?;
        Ok((
            LocalPrincipal {
                id,
                credential: credential.clone(),
            },
            credential,
        ))
    }
    pub fn authenticate(&self, id: &str, credential: &str) -> Result<LocalPrincipal> {
        valid_id(id)?;
        if credential.len() != 64 {
            bail!("invalid local credentials");
        }
        let principal = LocalPrincipal {
            id: id.into(),
            credential: credential.into(),
        };
        let _lock = self.lock()?;
        Self::authorize(&self.load()?, &principal)?;
        Ok(principal)
    }
    pub(super) fn authorize(index: &Index, principal: &LocalPrincipal) -> Result<()> {
        let expected = index
            .principals
            .get(&principal.id)
            .ok_or_else(|| anyhow::anyhow!("unauthenticated local principal"))?;
        let actual = digest(principal.credential.as_bytes());
        // Fixed-length comparison avoids credential-prefix timing leaks.
        let diff = expected
            .bytes()
            .zip(actual.bytes())
            .fold(0u8, |v, (a, b)| v | (a ^ b));
        if expected.len() != actual.len() || diff != 0 {
            bail!("unauthenticated local principal");
        }
        Ok(())
    }
    pub fn put_blob(
        &self,
        principal: &LocalPrincipal,
        bytes: &[u8],
        mime: &str,
    ) -> Result<BlobRef> {
        let _lock = self.lock()?;
        let mut index = self.load()?;
        Self::authorize(&index, principal)?;
        let reference = blobs::put(&self.root.join("blobs"), bytes, mime)?;
        let grants = index.uploads.entry(principal.id.clone()).or_default();
        if !grants.contains(&reference.digest) {
            grants.push(reference.digest.clone());
        }
        self.save(&index)?;
        Ok(reference)
    }
    /// Atomic head CAS and receipt commit. A replay is valid only for the same
    /// authenticated owner, operation identity and complete request payload.
    pub fn mutate(&self, principal: &LocalPrincipal, request: Mutation) -> Result<Receipt> {
        valid_id(&request.operation_id)?;
        let _lock = self.lock()?;
        let mut index = self.load()?;
        Self::authorize(&index, principal)?;
        let revision = Revision {
            schema: SCHEMA,
            artifact: request.artifact.clone(),
            owner: principal.id.clone(),
            parent: request.expected.clone(),
            title: request.title.clone(),
            kind: request.kind.clone(),
            content: request.content.clone(),
            assets: request.assets.clone(),
            legacy_identity: request.legacy_identity.clone(),
        };
        revision.validate()?;
        let payload = digest(&serde_json::to_vec(&request)?);
        let receipt_key = format!("{}:{}", principal.id, request.operation_id);
        if let Some(receipt) = index.receipts.get(&receipt_key) {
            if receipt.request_digest != payload {
                bail!("idempotency operation payload mismatch");
            }
            return Ok(receipt.clone());
        }
        if let Some(head) = index.heads.get(&request.artifact) {
            let current = index
                .revisions
                .get(head)
                .ok_or_else(|| anyhow::anyhow!("broken head"))?;
            if current.owner != principal.id {
                bail!("artifact owner access denied");
            }
        }
        if index.heads.get(&request.artifact) != request.expected.as_ref() {
            bail!(
                "artifact version conflict: current={:?}; request preserved",
                index.heads.get(&request.artifact)
            );
        }
        for blob in std::iter::once(&revision.content).chain(revision.assets.values()) {
            if !index
                .uploads
                .get(&principal.id)
                .is_some_and(|g| g.contains(&blob.digest))
            {
                bail!("blob staging grant denied");
            }
        }
        self.verify_revision(&revision)?;
        let id = revision.id()?;
        let receipt = Receipt {
            operation_id: request.operation_id,
            request_digest: payload,
            artifact: request.artifact.clone(),
            revision: id.clone(),
            owner: principal.id.clone(),
        };
        index.revisions.insert(id.clone(), revision);
        index.heads.insert(request.artifact, id);
        index.receipts.insert(receipt_key, receipt.clone());
        self.save(&index)?;
        Ok(receipt)
    }
    pub fn head(&self, principal: &LocalPrincipal, artifact: &str) -> Result<(String, Revision)> {
        valid_id(artifact)?;
        let _lock = self.lock()?;
        let index = self.load()?;
        Self::authorize(&index, principal)?;
        let id = index
            .heads
            .get(artifact)
            .ok_or_else(|| anyhow::anyhow!("artifact unavailable"))?;
        let revision = self.owned(&index, principal, id)?;
        Ok((id.clone(), revision.clone()))
    }
    fn owned<'a>(
        &self,
        index: &'a Index,
        principal: &LocalPrincipal,
        id: &str,
    ) -> Result<&'a Revision> {
        let revision = index
            .revisions
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("revision unavailable"))?;
        if revision.owner != principal.id {
            bail!("artifact owner access denied");
        }
        Ok(revision)
    }
    pub fn revision(&self, principal: &LocalPrincipal, id: &str) -> Result<Revision> {
        valid_digest(id)?;
        let _lock = self.lock()?;
        let index = self.load()?;
        Self::authorize(&index, principal)?;
        Ok(self.owned(&index, principal, id)?.clone())
    }
    /// Blob access must be bound to a revision owned by this principal. A
    /// digest alone is deliberately insufficient, even when content is deduplicated.
    pub fn read_blob(
        &self,
        principal: &LocalPrincipal,
        revision_id: &str,
        reference: &BlobRef,
    ) -> Result<Vec<u8>> {
        let _lock = self.lock()?;
        let index = self.load()?;
        Self::authorize(&index, principal)?;
        let revision = self.owned(&index, principal, revision_id)?;
        if &revision.content != reference && !revision.assets.values().any(|a| a == reference) {
            bail!("blob is not granted by revision");
        }
        blobs::verify(&self.root.join("blobs"), reference)
    }
    fn verify_revision(&self, revision: &Revision) -> Result<()> {
        blobs::verify(&self.root.join("blobs"), &revision.content)?;
        for asset in revision.assets.values() {
            blobs::verify(&self.root.join("blobs"), asset)?;
        }
        Ok(())
    }
    pub(super) fn load(&self) -> Result<Index> {
        let path = self.root.join("index.json");
        if !path.try_exists()? {
            return Ok(Index {
                schema: SCHEMA,
                ..Default::default()
            });
        }
        let index: Index = serde_json::from_slice(&blobs::read(&path, MAX_INDEX_BYTES)?)?;
        if index.schema != SCHEMA {
            bail!("unsupported index schema");
        }
        for (id, revision) in &index.revisions {
            revision.validate()?;
            if revision.id()? != *id || !index.principals.contains_key(&revision.owner) {
                bail!("corrupt revision index");
            }
            self.verify_revision(revision)?;
            if let Some(parent) = &revision.parent {
                let previous = index
                    .revisions
                    .get(parent)
                    .ok_or_else(|| anyhow::anyhow!("missing revision parent"))?;
                if previous.owner != revision.owner || previous.artifact != revision.artifact {
                    bail!("invalid revision parent");
                }
            }
        }
        for (artifact, head) in &index.heads {
            if index
                .revisions
                .get(head)
                .is_none_or(|r| &r.artifact != artifact)
            {
                bail!("corrupt head index");
            }
        }
        for receipt in index.receipts.values() {
            if index
                .revisions
                .get(&receipt.revision)
                .is_none_or(|r| r.owner != receipt.owner || r.artifact != receipt.artifact)
            {
                bail!("corrupt mutation receipt");
            }
        }
        Ok(index)
    }
    fn save(&self, index: &Index) -> Result<()> {
        let bytes = serde_json::to_vec(index)?;
        if bytes.len() as u64 > MAX_INDEX_BYTES {
            bail!("artifact index quota exceeded");
        }
        blobs::atomic(&self.root.join("index.json"), &bytes)
    }
    pub(super) fn lock(&self) -> Result<File> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
        }
        let file = options.open(self.root.join("lock"))?;
        if !file.metadata()?.is_file() {
            bail!("unsafe lock file");
        }
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!("artifact repository busy; retry request")
            }
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}
