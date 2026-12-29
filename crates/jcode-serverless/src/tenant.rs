#[cfg(unix)]
mod files;
mod grants;
pub use grants::{ProxyGrant, WorkerGrant};

use super::{SecretString, isolation};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct RemoteId(String);

impl TryFrom<String> for RemoteId {
    type Error = anyhow::Error;
    fn try_from(id: String) -> Result<Self> {
        anyhow::ensure!(
            isolation::valid_remote(id.as_bytes()),
            "invalid remote tenant id"
        );
        Ok(Self(id))
    }
}

/// Strongly typed tenant identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum TenantId {
    /// Single-tenant local usage (zero overhead, direct `~/.jcode` & direct HTTPS).
    Local,
    /// Multi-tenant hosted user/account ID (validated safe identifier).
    Remote(RemoteId),
}

impl TenantId {
    pub fn remote(id: impl Into<String>) -> Result<Self> {
        Ok(Self::Remote(RemoteId::try_from(id.into())?))
    }

    /// Shared worker registry namespace, used on both attach and dispatch.
    pub fn session_key(&self, session: &str) -> String {
        isolation::session_parts(self.as_key(), session).concat()
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    pub fn as_key(&self) -> &str {
        match self {
            Self::Local => "local",
            Self::Remote(id) => id.0.as_str(),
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
    AuthProxy { endpoint: String, grant: ProxyGrant },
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
            TenantId::Remote(id) => base_dir.join("tenants").join(&id.0),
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

    /// Open a persistent advisory lock file without truncating its contents.
    pub fn scoped_lock_file(&self, rel: impl AsRef<Path>) -> Result<std::fs::File> {
        let path = self.resolve(rel)?;
        #[cfg(unix)]
        if !self.tenant_id.is_local() {
            return Ok(self.open_hosted(&path, true)?);
        }
        std::fs::create_dir_all(path.parent().context("missing lock parent")?)?;
        Ok(std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?)
    }

    pub fn replace_scoped(&self, rel: impl AsRef<Path>, bytes: &[u8]) -> Result<()> {
        use std::io::Write;
        let path = self.resolve(rel)?;
        anyhow::ensure!(path != self.root, "missing snapshot name");
        #[cfg(unix)]
        if !self.tenant_id.is_local() {
            return Ok(self.replace_hosted(&path, bytes)?);
        }
        let parent = path.parent().context("missing snapshot parent")?;
        std::fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(&path)?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    }

    pub(crate) fn remove_scoped(&self, rel: impl AsRef<Path>) -> Result<()> {
        let path = self.resolve(rel)?;
        anyhow::ensure!(path != self.root, "missing filename");
        #[cfg(unix)]
        if !self.tenant_id.is_local() {
            return Ok(self.unlink_hosted(&path)?);
        }
        Ok(std::fs::remove_file(path)?)
    }

    pub fn read_optional(&self, rel: impl AsRef<Path>) -> Result<Option<Vec<u8>>> {
        match self.read_scoped(rel) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    pub fn write_scoped(&self, rel: impl AsRef<Path>, bytes: &[u8]) -> Result<PathBuf> {
        let path = self.resolve(rel)?;
        #[cfg(unix)]
        if !self.tenant_id.is_local() {
            use std::io::Write;
            let mut file = self.open_hosted(&path, true)?;
            file.set_len(0)?;
            file.write_all(bytes)?;
            return Ok(path);
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        std::fs::write(&path, bytes)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(path)
    }

    pub(crate) fn scoped_reader(&self, rel: impl AsRef<Path>) -> Result<std::fs::File> {
        let path = self.resolve(rel)?;
        #[cfg(unix)]
        if !self.tenant_id.is_local() {
            return Ok(self.open_hosted(&path, false)?);
        }
        std::fs::File::open(&path).with_context(|| format!("failed to read {}", path.display()))
    }

    pub fn read_scoped(&self, rel: impl AsRef<Path>) -> Result<Vec<u8>> {
        use std::io::Read;
        let mut bytes = Vec::new();
        self.scoped_reader(rel)?.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// Per-request / per-session capability passed through the runtime.
#[derive(Debug, Clone)]
pub struct TenantContext {
    pub(crate) sandbox: Option<crate::gateway::MobileWorkspace>,
    /// Set only after verification at the gateway or under the checkpoint lease.
    pub(crate) grant_provider: Option<String>,
    store: TenantStore,
    transport: CredentialTransport,
    vault_routes: crate::gateway::LiveVaultRoutes,
}

impl TenantContext {
    /// Account-bound workspace for a direct phone or opted-in native turn.
    /// A retained context does not keep the request's authority alive.
    pub fn sandbox_workspace(&self, session: &str) -> Option<&crate::gateway::MobileWorkspace> {
        self.sandbox
            .as_ref()
            .filter(|w| w.owns(self.tenant_id(), session))
    }

    /// Only direct phone turns need mobile history, prompts and worker scope.
    pub fn mobile_workspace(&self, session: &str) -> Option<&crate::gateway::MobileWorkspace> {
        self.sandbox_workspace(session).filter(|w| w.is_mobile())
    }

    /// A directly hosted phone turn cannot inherit a client worker with the
    /// same public session ID. This also scopes its background jobs and swarm.
    pub fn execution_scope(&self, session: &str) -> String {
        self.mobile_workspace(session)
            .map(|w| w.session().to_owned())
            .unwrap_or_else(|| self.tenant_id().session_key(session))
    }

    pub fn tenant_id(&self) -> &TenantId {
        self.store.tenant_id()
    }
    pub fn store(&self) -> &TenantStore {
        &self.store
    }
    pub fn transport(&self) -> &CredentialTransport {
        &self.transport
    }
    pub fn vault_routes(&self) -> &crate::gateway::LiveVaultRoutes {
        &self.vault_routes
    }

    pub fn hosted(
        tenant: TenantId,
        base: &Path,
        endpoint: impl Into<String>,
        signer: &crate::auth_proxy::TenantGrantSigner,
        provider: &str,
        ttl: u64,
    ) -> Result<Self> {
        let grant = signer.issue(&tenant, provider, ttl);
        Self::with_grant(tenant, base, endpoint, grant)
    }

    pub fn local(jcode_home: PathBuf) -> Self {
        Self {
            sandbox: None,
            grant_provider: None,
            store: TenantStore::local(jcode_home),
            transport: CredentialTransport::Direct,
            vault_routes: Default::default(),
        }
    }

    // Only fixtures can supply an independently constructed grant.
    #[cfg(test)]
    pub(crate) fn remote(
        tenant: TenantId,
        base: &Path,
        endpoint: impl Into<String>,
        grant: SecretString,
    ) -> Result<Self> {
        Self::with_grant(tenant, base, endpoint, grant)
    }

    fn with_grant(
        tenant_id: TenantId,
        base_dir: &Path,
        proxy_endpoint: impl Into<String>,
        grant: SecretString,
    ) -> Result<Self> {
        anyhow::ensure!(!tenant_id.is_local(), "expected hosted tenant");
        let store = TenantStore::for_tenant(base_dir, tenant_id)?;
        Ok(Self {
            sandbox: None,
            grant_provider: None,
            vault_routes: crate::gateway::LiveVaultRoutes::hosted(&store),
            store,
            transport: CredentialTransport::AuthProxy {
                endpoint: proxy_endpoint.into(),
                grant: grant.into(),
            },
        })
    }

    /// Scoped key for MCP pools, prompt caches, and worker pools so tenants never collide.
    pub fn scoped_key(&self, resource: &str) -> String {
        format!("{}:{resource}", self.tenant_id().as_key())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_identity_validation_survives_serde() {
        for id in ["", "local", "..", "a/b", "a:b", "é", &"a".repeat(129)] {
            assert!(TenantId::remote(id).is_err());
            let json = serde_json::json!({"kind":"remote", "id":id});
            assert!(serde_json::from_value::<TenantId>(json).is_err());
        }
        let id = "A_0-".repeat(32);
        let tenant = TenantId::remote(&id).unwrap();
        let json = serde_json::json!({"kind":"remote", "id":id});
        assert_eq!(serde_json::to_value(&tenant).unwrap(), json);
        assert_eq!(serde_json::from_value::<TenantId>(json).unwrap(), tenant);
    }

    #[test]
    fn hosted_worker_encoding_round_trips_every_length() {
        for m in 1..=128 {
            let owner = TenantId::remote("a".repeat(m)).unwrap();
            for n in 1..=128 {
                let session = "b".repeat(n);
                let key = owner.session_key(&session);
                assert_eq!(
                    key.split_once("::"),
                    Some((owner.as_key(), session.as_str()))
                );
            }
        }
        let owner = TenantId::remote("a-b").unwrap();
        assert_eq!(owner.session_key("a-b"), "a-b::a-b");
    }

    #[test]
    fn hosted_grant_store_and_worker_share_one_owner() {
        let root = tempfile::tempdir().unwrap();
        let signer = crate::auth_proxy::TenantGrantSigner::new(SecretString::new("test"));
        let context = |id| TenantContext::hosted(id, root.path(), "test", &signer, "test", 60);
        assert!(context(TenantId::Local).is_err());
        for name in ["a", "aa", "a-b"] {
            let ctx = context(TenantId::remote(name).unwrap()).unwrap();
            let CredentialTransport::AuthProxy { grant, .. } = ctx.transport() else {
                panic!()
            };
            assert_eq!(
                signer.verify(grant.current().unwrap().expose()).unwrap().0,
                name
            );
            assert_eq!(ctx.store().root(), root.path().join("tenants").join(name));
            assert_eq!(
                ctx.tenant_id().session_key("shared"),
                format!("{name}::shared")
            );
        }
    }
}
