//! Full, versioned snapshots. The file is plaintext secret material and must
//! reside on a private volume. An exclusive lifetime lock prevents two proxies
//! from silently overwriting each other's tenants.
use super::*;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct VaultFile {
    path: PathBuf,
    _lock: File,
    dirty: AtomicBool,
}

impl Drop for VaultFile {
    fn drop(&mut self) {
        // Explicitly release the lifetime lock even if a concurrently spawned
        // child briefly inherited the open file description before exec.
        if let Err(err) = self._lock.unlock() {
            eprintln!("auth proxy vault unlock failed: {err}");
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    format: String,
    version: u32,
    tenants: BTreeMap<String, DurableTenant>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DurableTenant {
    #[serde(with = "secret_map")]
    credentials: HashMap<String, SecretString>,
    routing: Option<jcode_provider_core::VaultRoutingManifest>,
    routing_revision: u64,
    #[serde(default)]
    oauth_credentials: HashMap<String, DurableOAuth>,
    #[serde(default)]
    import_origins: HashMap<String, (String, String)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct DurableOAuth {
    credential: super::oauth::OAuthCredential,
    rejected: bool,
    retry_after_unix_ms: u64,
}

mod secret_map {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(
        map: &HashMap<String, SecretString>,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(map.iter().map(|(slot, secret)| (slot, secret.expose())))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<HashMap<String, SecretString>, D::Error> {
        Ok(HashMap::<String, String>::deserialize(deserializer)?
            .into_iter()
            .map(|(slot, secret)| (slot, SecretString::new(secret)))
            .collect())
    }
}

impl TenantSecretVault {
    /// Load an existing versioned snapshot or legacy tenant -> provider -> key
    /// seed, then use this path for every subsequent full snapshot. Missing
    /// files are initialized empty. Invalid files fail startup, never reset.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        anyhow::ensure!(parent.is_dir(), "vault directory does not exist");
        reject_symlink(&path)?;
        let mut lock_name = path.as_os_str().to_os_string();
        lock_name.push(".lock");
        let lock_path = PathBuf::from(lock_name);
        reject_symlink(&lock_path)?;
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(lock_path).context("cannot open vault lock")?;
        lock.try_lock().context("vault file is already in use")?;
        secure_permissions(&lock)?;
        let state = match File::open(&path) {
            Ok(file) => {
                secure_permissions(&file)?;
                let raw = zeroize::Zeroizing::new(
                    std::fs::read(&path).context("cannot read vault snapshot")?,
                );
                decode(&raw)?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => VaultState::default(),
            Err(_) => bail!("cannot open vault snapshot"),
        };
        let vault = Self {
            state: Arc::new(RwLock::new(state)),
            persistence: Some(Arc::new(VaultFile {
                path,
                _lock: lock,
                dirty: AtomicBool::new(false),
            })),
            ..Self::default()
        };
        {
            let state = vault.state.read().unwrap_or_else(|e| e.into_inner());
            // Also upgrades legacy seeds and ensures a missing file exists
            // before accepting any requests.
            vault.persist_state(&state)?;
        }
        Ok(vault)
    }

    pub(super) fn persist_state(&self, state: &VaultState) -> Result<()> {
        if let Some(file) = &self.persistence {
            file.write(state)?;
            file.dirty.store(false, Ordering::Release);
        }
        Ok(())
    }

    pub(super) fn persist_rotated_state(&self, state: &VaultState) -> Result<()> {
        if let Err(error) = self.persist_state(state) {
            if let Some(file) = &self.persistence {
                file.dirty.store(true, Ordering::Release);
            }
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn flush_pending(&self) -> Result<()> {
        if let Some(file) = &self.persistence
            && file.dirty.load(Ordering::Acquire)
        {
            let state = self.state.write().unwrap_or_else(|e| e.into_inner());
            self.persist_state(&state)?;
        }
        Ok(())
    }

    // Call while holding the state read lock so a concurrent failed rotation
    // cannot mark the vault dirty between this check and serving a credential.
    pub(super) fn persistence_ready(&self) -> bool {
        !self
            .persistence
            .as_ref()
            .is_some_and(|file| file.dirty.load(Ordering::Acquire))
    }
}

fn reject_symlink(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => anyhow::ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "vault path must be a regular file"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => bail!("cannot inspect vault path"),
    }
    Ok(())
}

fn secure_permissions(file: &File) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .context("cannot secure vault permissions")?;
    }
    Ok(())
}

impl VaultFile {
    fn write(&self, state: &VaultState) -> Result<()> {
        let mut tenants: BTreeMap<String, DurableTenant> = BTreeMap::new();
        for ((tenant, slot), secret) in &state.secrets {
            tenants
                .entry(tenant.clone())
                .or_default()
                .credentials
                .insert(slot.clone(), secret.clone());
        }
        for (tenant, routing) in &state.routing {
            tenants.entry(tenant.clone()).or_default().routing = Some(routing.clone());
        }
        for (tenant, revision) in &state.revisions {
            tenants.entry(tenant.clone()).or_default().routing_revision = *revision;
        }
        for ((tenant, slot), credential) in &state.oauth {
            tenants
                .entry(tenant.clone())
                .or_default()
                .oauth_credentials
                .insert(
                    slot.clone(),
                    DurableOAuth {
                        credential: credential.clone(),
                        rejected: credential.rejected,
                        retry_after_unix_ms: credential.retry_after_unix_ms,
                    },
                );
        }
        for ((tenant, slot), origin) in &state.import_origins {
            tenants
                .entry(tenant.clone())
                .or_default()
                .import_origins
                .insert(slot.clone(), origin.clone());
        }
        let snapshot = Snapshot {
            format: "jcode-auth-proxy-vault".into(),
            version: 1,
            tenants,
        };
        let raw = zeroize::Zeroizing::new(
            serde_json::to_vec(&snapshot)
                .map_err(|_| anyhow::anyhow!("cannot encode vault snapshot"))?,
        );
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp =
            tempfile::NamedTempFile::new_in(parent).context("cannot create vault snapshot")?;
        secure_permissions(temp.as_file())?;
        temp.write_all(&raw)
            .context("cannot write vault snapshot")?;
        temp.as_file()
            .sync_all()
            .context("cannot sync vault snapshot")?;
        temp.persist(&self.path)
            .map_err(|_| anyhow::anyhow!("cannot replace vault snapshot"))?;
        // After rename, a directory fsync failure has an uncertain durability
        // outcome. Do not acknowledge the update as durable.
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .context("cannot sync vault directory")?;
        Ok(())
    }
}

fn decode(raw: &[u8]) -> Result<VaultState> {
    // Inspect only the format tag. Parsing errors deliberately omit serde's
    // details, which can include fragments of secret-bearing input.
    let value: serde_json::Value =
        serde_json::from_slice(raw).map_err(|_| anyhow::anyhow!("invalid vault snapshot"))?;
    if !value
        .get("format")
        .is_some_and(serde_json::Value::is_string)
    {
        let legacy: HashMap<String, HashMap<String, String>> = serde_json::from_value(value)
            .map_err(|_| anyhow::anyhow!("invalid legacy vault seed"))?;
        let mut state = VaultState::default();
        for (tenant, credentials) in legacy {
            TenantId::remote(tenant.clone())
                .map_err(|_| anyhow::anyhow!("invalid vault tenant"))?;
            for (slot, secret) in credentials {
                state
                    .secrets
                    .insert((tenant.clone(), slot), SecretString::new(secret));
            }
            state.revisions.insert(tenant, 1);
        }
        return Ok(state);
    }
    let snapshot: Snapshot =
        serde_json::from_value(value).map_err(|_| anyhow::anyhow!("invalid vault snapshot"))?;
    anyhow::ensure!(
        snapshot.format == "jcode-auth-proxy-vault" && snapshot.version == 1,
        "unsupported vault snapshot version"
    );
    let mut state = VaultState::default();
    for (tenant, persisted) in snapshot.tenants {
        TenantId::remote(tenant.clone()).map_err(|_| anyhow::anyhow!("invalid vault tenant"))?;
        let credentials: HashMap<String, String> = persisted
            .credentials
            .iter()
            .map(|(slot, secret)| (slot.clone(), secret.expose().to_string()))
            .collect();
        if let Some(routing) = &persisted.routing {
            super::routing::validate_manifest(routing, &credentials)?;
        }
        let mut oauth = HashMap::new();
        for (slot, durable) in persisted.oauth_credentials {
            let mut credential = durable.credential;
            credential.rejected = durable.rejected;
            credential.retry_after_unix_ms = durable.retry_after_unix_ms;
            oauth.insert(slot, credential);
        }
        super::oauth::validate_oauth(&oauth, &credentials)?;
        for (slot, secret) in persisted.credentials {
            state.secrets.insert((tenant.clone(), slot), secret);
        }
        for (slot, credential) in oauth {
            state.oauth.insert((tenant.clone(), slot), credential);
        }
        for (slot, origin) in persisted.import_origins {
            state.import_origins.insert((tenant.clone(), slot), origin);
        }
        if let Some(routing) = persisted.routing {
            state.routing.insert(tenant.clone(), routing);
        }
        state.revisions.insert(tenant, persisted.routing_revision);
    }
    Ok(state)
}
