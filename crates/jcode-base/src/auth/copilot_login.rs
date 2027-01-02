//! A device grant stays bound to its original host and local selection.
use super::*;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopilotLogin {
    host: String,
    config_path: PathBuf,
    #[serde(default)]
    config_target: Option<PathBuf>,
    credentials_path: PathBuf,
    config_version: Option<String>,
    credentials_version: Option<String>,
}

impl CopilotLogin {
    pub fn begin(host: Option<&str>) -> Result<Self> {
        let configured = CopilotEndpoints::load()?;
        let endpoints = match host {
            Some(host) => CopilotEndpoints::from_enterprise_url(Some(host))?,
            None => configured,
        };
        let config_path = std::path::absolute(config_path()?)?;
        let config_target = crate::config::Config::write_target()?;
        let credentials_path = std::path::absolute(saved_hosts_path())?;
        Ok(Self {
            host: endpoints.host,
            config_version: version(&config_target)?,
            config_target: Some(config_target),
            credentials_version: version(&credentials_path)?,
            config_path,
            credentials_path,
        })
    }

    pub fn endpoints(&self) -> Result<CopilotEndpoints> {
        CopilotEndpoints::from_enterprise_url(Some(&self.host))
    }

    /// Call only after the captured host has accepted the grant's token exchange.
    pub fn finish(&self, token: &str, username: &str) -> Result<()> {
        anyhow::ensure!(!token.trim().is_empty(), "Empty Copilot token");
        let endpoints = self.endpoints()?;
        let config_path = std::path::absolute(config_path()?)?;
        let hosts_path = std::path::absolute(saved_hosts_path())?;
        anyhow::ensure!(
            config_path == self.config_path && hosts_path == self.credentials_path,
            "Copilot login home changed; start a new login"
        );
        let _selection = crate::config::Config::lock_for_update()?;
        let config_target = crate::config::Config::write_target()?;
        anyhow::ensure!(
            self.config_target.as_ref() == Some(&config_target),
            "Copilot config target changed; start a new login"
        );
        let directory = hosts_path
            .parent()
            .context("No Copilot credential directory")?;
        std::fs::create_dir_all(directory)?;
        crate::platform::set_directory_permissions_owner_only(directory)?;
        let _credentials = super::super::account_store::lock_store(directory, "hosts.json")?;
        anyhow::ensure!(
            version(&config_target)? == self.config_version
                && version(&hosts_path)? == self.credentials_version,
            "Copilot settings or credentials changed during login; start a new login"
        );

        let mut config = crate::config::Config::load_for_update()?;
        let previous = read_optional(&hosts_path)?;
        let mut hosts: serde_json::Map<String, Value> = match &previous {
            Some(bytes) => serde_json::from_slice(bytes)
                .context("Refusing to overwrite malformed Copilot credentials")?,
            None => serde_json::Map::new(),
        };
        let entry = hosts
            .entry(endpoints.host.clone())
            .or_insert_with(|| Value::Object(Default::default()));
        let entry = entry
            .as_object_mut()
            .context("Refusing to overwrite malformed Copilot host credentials")?;
        entry.insert("user".into(), Value::String(username.into()));
        entry.insert("oauth_token".into(), Value::String(token.into()));
        entry.insert("jcode_saved".into(), Value::Bool(true));
        let contents = serde_json::to_string_pretty(&hosts)?;
        config.provider.copilot_enterprise_url =
            endpoints.is_enterprise().then_some(endpoints.host);
        crate::storage::write_text_secret(&hosts_path, &contents)?;
        let mut save_config = || -> Result<()> {
            let entry = crate::config::Config::trusted_external_auth_path_entry(
                COPILOT_HOSTS_AUTH_SOURCE_ID,
                &hosts_path,
            )?;
            if !config
                .auth
                .trusted_external_source_paths
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&entry))
            {
                config.auth.trusted_external_source_paths.push(entry);
                config.auth.trusted_external_source_paths.sort();
                config.auth.trusted_external_source_paths.dedup();
            }
            // An unrelated process may have changed the selection while the file
            // was being written. Never replace that newer choice.
            anyhow::ensure!(
                crate::config::Config::write_target()? == config_target
                    && version(&config_target)? == self.config_version,
                "Copilot settings changed during login; start a new login"
            );
            crate::config::Config::write_contents(&config_target, &toml::to_string_pretty(&config)?)
        };
        if let Err(error) = save_config() {
            match previous {
                Some(bytes) => {
                    crate::storage::write_text_secret(&hosts_path, std::str::from_utf8(&bytes)?)
                }
                None => std::fs::remove_file(&hosts_path).map_err(Into::into),
            }
            .context("Copilot settings save failed and credentials could not be restored")?;
            return Err(error);
        }
        crate::config::Config::invalidate_cache();
        super::super::AuthStatus::invalidate_cache();
        Ok(())
    }
}

fn config_path() -> Result<PathBuf> {
    crate::config::Config::path().context("No config path")
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {
            crate::storage::validate_external_auth_file(path)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("Failed to inspect {}", path.display()));
        }
    }
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Failed to read {}", path.display())),
    }
}

fn version(path: &Path) -> Result<Option<String>> {
    Ok(read_optional(path)?.map(|bytes| format!("{:x}", Sha256::digest(bytes))))
}
