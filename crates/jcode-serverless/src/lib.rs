// Purpose: Shared tenant, store and credential-transport primitives for local and multi-tenant serverless Jcode.
//! Unified local-first and multi-tenant serverless primitives for Jcode.
//!
//! Both local `jcode` and a hosted multi-tenant runtime share the exact same
//! abstractions:
//! - [`TenantId`] / [`TenantContext`] scope every session, store, MCP pool, and
//!   prompt-cache key.
//! - [`TenantStore`] maps directly to `~/.jcode` in local mode and to isolated
//!   per-tenant directories/databases in multi-tenant mode.
//! - [`CredentialTransport`] is [`CredentialTransport::Direct`] locally (zero
//!   network hop) and [`CredentialTransport::AuthProxy`] in serverless mode so
//!   the shared runtime never holds raw user API keys in memory.

pub mod auth_proxy;
pub mod gateway;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// Secret wrapper that redacts itself in `Debug`/`Display` and zeroes memory on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // SAFETY: zeroing the underlying UTF-8 buffer with NUL bytes preserves
        // valid UTF-8 before deallocation.
        unsafe {
            for b in self.0.as_bytes_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        self.0.clear();
    }
}

/// Strongly typed tenant identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum TenantId {
    /// Single-tenant local usage (zero overhead, direct `~/.jcode` & direct HTTPS).
    Local,
    /// Multi-tenant hosted user/account ID (validated safe identifier).
    Remote(String),
}

impl TenantId {
    pub fn remote(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            bail!("invalid remote tenant id `{id}`");
        }
        Ok(Self::Remote(id))
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    pub fn as_key(&self) -> &str {
        match self {
            Self::Local => "local",
            Self::Remote(id) => id.as_str(),
        }
    }
}

/// How outbound model / remote-MCP / API requests attach credentials.
#[derive(Debug, Clone)]
pub enum CredentialTransport {
    /// Local single-tenant mode: attach local credentials directly (zero proxy hop).
    Direct,
    /// Multi-tenant serverless mode: send requests through an out-of-process Auth Proxy
    /// with a short-lived signed grant so the runtime never holds raw user API keys.
    AuthProxy {
        endpoint: String,
        grant: SecretString,
    },
}

impl CredentialTransport {
    pub fn is_direct(&self) -> bool {
        matches!(self, Self::Direct)
    }
}

/// Strictly tenant-scoped filesystem storage root (sessions, memory, search indexes).
#[derive(Debug, Clone)]
pub struct TenantStore {
    tenant_id: TenantId,
    root: PathBuf,
}

impl TenantStore {
    /// Local single-tenant store backed directly by `jcode_home` (zero extra nesting).
    pub fn local(jcode_home: PathBuf) -> Self {
        Self {
            tenant_id: TenantId::Local,
            root: jcode_home,
        }
    }

    /// Multi-tenant store under `<base_dir>/tenants/<tenant_id>`.
    pub fn for_tenant(base_dir: &Path, tenant_id: TenantId) -> Result<Self> {
        let root = match &tenant_id {
            TenantId::Local => base_dir.to_path_buf(),
            TenantId::Remote(id) => base_dir.join("tenants").join(id),
        };
        Ok(Self { tenant_id, root })
    }

    pub fn tenant_id(&self) -> &TenantId {
        &self.tenant_id
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a relative path strictly inside this tenant's root, rejecting any
    /// traversal (`..`, root dir, prefix).
    pub fn resolve(&self, rel: impl AsRef<Path>) -> Result<PathBuf> {
        let rel = rel.as_ref();
        for comp in rel.components() {
            match comp {
                Component::Normal(_) | Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    bail!(
                        "path `{}` escapes tenant `{}` store",
                        rel.display(),
                        self.tenant_id.as_key()
                    );
                }
            }
        }
        Ok(self.root.join(rel))
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn memory_dir(&self) -> PathBuf {
        self.root.join("memory")
    }

    pub fn search_index_dir(&self) -> PathBuf {
        self.root.join("search")
    }

    pub fn write_scoped(&self, rel: impl AsRef<Path>, bytes: &[u8]) -> Result<PathBuf> {
        let path = self.resolve(rel)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        std::fs::write(&path, bytes)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(path)
    }

    pub fn read_scoped(&self, rel: impl AsRef<Path>) -> Result<Vec<u8>> {
        let path = self.resolve(rel)?;
        std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))
    }
}

/// Per-request / per-session capability passed through the runtime.
#[derive(Debug, Clone)]
pub struct TenantContext {
    pub tenant_id: TenantId,
    pub store: TenantStore,
    pub transport: CredentialTransport,
}

impl TenantContext {
    pub fn local(jcode_home: PathBuf) -> Self {
        Self {
            tenant_id: TenantId::Local,
            store: TenantStore::local(jcode_home),
            transport: CredentialTransport::Direct,
        }
    }

    pub fn remote(
        tenant_id: TenantId,
        base_dir: &Path,
        proxy_endpoint: impl Into<String>,
        grant: SecretString,
    ) -> Result<Self> {
        let store = TenantStore::for_tenant(base_dir, tenant_id.clone())?;
        Ok(Self {
            tenant_id,
            store,
            transport: CredentialTransport::AuthProxy {
                endpoint: proxy_endpoint.into(),
                grant,
            },
        })
    }

    /// Scoped key for MCP pools, prompt caches, and worker pools so tenants never collide.
    pub fn scoped_key(&self, resource: &str) -> String {
        format!("{}:{resource}", self.tenant_id.as_key())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_string_redacts_debug_and_display() {
        let s = SecretString::new("sk-ant-super-secret-canary");
        assert_eq!(format!("{s}"), "[REDACTED]");
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(s.expose(), "sk-ant-super-secret-canary");
    }

    #[test]
    fn tenant_store_isolates_tenants_and_blocks_traversal() {
        let base = tempfile::tempdir().unwrap();
        let a =
            TenantStore::for_tenant(base.path(), TenantId::remote("tenant-a").unwrap()).unwrap();
        let b =
            TenantStore::for_tenant(base.path(), TenantId::remote("tenant-b").unwrap()).unwrap();

        a.write_scoped("sessions/s1.json", b"SECRET_A_TRANSCRIPT")
            .unwrap();
        b.write_scoped("sessions/s1.json", b"SECRET_B_TRANSCRIPT")
            .unwrap();

        assert_eq!(
            a.read_scoped("sessions/s1.json").unwrap(),
            b"SECRET_A_TRANSCRIPT"
        );
        assert_eq!(
            b.read_scoped("sessions/s1.json").unwrap(),
            b"SECRET_B_TRANSCRIPT"
        );

        // Tenant B cannot traverse into Tenant A's directory.
        assert!(b.resolve("../tenant-a/sessions/s1.json").is_err());
        assert!(b.resolve("/etc/passwd").is_err());
    }

    #[test]
    fn local_context_uses_direct_transport_and_exact_home() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TenantContext::local(dir.path().to_path_buf());
        assert!(ctx.tenant_id.is_local());
        assert!(ctx.transport.is_direct());
        assert_eq!(ctx.store.root(), dir.path());
        assert_eq!(ctx.scoped_key("mcp"), "local:mcp");
    }
}
