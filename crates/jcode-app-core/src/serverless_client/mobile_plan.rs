//! Explicit, per-account Jcode subscription for a full, managed Cloud VM.
//! Never infer permission to use plan credit from a missing hosted login.
use super::*;
use crate::subscription_catalog as catalog;
use anyhow::ensure;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MobileCloudPlan {
    account_id: String,
    model: String,
    use_jcode_plan: bool,
}

impl MobileCloudPlan {
    // The direct iPhone and single-use execution paths have no subscription
    // key and must never use the VM's model transport.
    pub fn configured() -> Result<Option<Self>> {
        #[cfg(target_os = "linux")]
        if std::path::Path::new("/opt/jcode-cloud/ready").is_file() && !isolated() {
            return Self::read(&crate::storage::app_config_dir()?.join("mobile-cloud-plan.json"));
        }
        Ok(None)
    }

    #[cfg(target_os = "linux")]
    fn read(path: &std::path::Path) -> Result<Option<Self>> {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let file = match std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => anyhow::bail!("Cannot open mobile Cloud plan selection"),
        };
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.uid() == jcode_sys::geteuid() && meta.mode() & 0o077 == 0,
            "Mobile Cloud plan selection must be a private, owner-only file"
        );
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 4096, "Mobile Cloud plan selection too large");
        let plan: Self = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("Invalid mobile Cloud plan selection"))?;
        plan.validate()?;
        Ok(Some(plan))
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.use_jcode_plan
                && jcode_serverless::TenantId::remote(&self.account_id).is_ok()
                && catalog::canonical_model_id(&self.model) == Some(self.model.as_str()),
            "Expected an account and an exact Jcode plan model"
        );
        Ok(())
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub async fn bootstrap(&self, url: &str) -> Result<GrantExchange> {
        self.validate()?;
        ensure!(
            !isolated()
                && url == DEFAULT_SERVERLESS_URL
                && catalog::configured_api_base()
                    .as_deref()
                    .is_none_or(|s| s == catalog::DEFAULT_JCODE_API_BASE)
                && [
                    "JCODE_PROVIDER_PROFILE_NAME",
                    "JCODE_PROVIDER_PROFILE_ACTIVE",
                    "JCODE_NAMED_PROVIDER_PROFILE"
                ]
                .iter()
                .all(|k| jcode_env::var_os(k).is_none()),
            "Mobile Cloud plans require the standard Jcode account and gateway"
        );
        let token =
            catalog::configured_api_key().context("Sign in to the selected Jcode account")?;
        let exchange = self.grant(url, &token).await?;
        // Keep the vault read-only through startup, turn routing and renewal.
        crate::env::set_var(mobile_relay::READ_ONLY, "1");
        install_grant(url, &exchange, &[]);
        Ok(exchange)
    }

    pub(super) async fn grant(&self, url: &str, token: &str) -> Result<GrantExchange> {
        // Same gateway agent, native history and Stop as the normal relay.
        // Only the account's managed model call runs through the VM adapter.
        conversation::require_context_support(url, None, true).await?;
        let mut ex = exchange_grant(url, token, "worker", HashMap::new()).await?;
        ensure!(
            ex.provider == "worker"
                && ex.tenant_id == self.account_id
                && !ex.grant.is_empty()
                && ex.imported_providers == 0,
            "Mobile Cloud plan does not match this account"
        );
        ex.stored_providers.clear();
        Ok(ex)
    }
}

fn isolated() -> bool {
    [
        "JCODE_EXECUTION_ACCOUNT_SHA256",
        "JCODE_MOBILE_GRANT_B64",
        "JCODE_MOBILE_EXECUTION",
    ]
    .iter()
    .any(|k| jcode_env::var_os(k).is_some())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn mobile_plan_never_uses_an_execution_workspace() {
        for name in [
            "JCODE_MOBILE_EXECUTION",
            "JCODE_EXECUTION_ACCOUNT_SHA256",
            "JCODE_MOBILE_GRANT_B64",
        ] {
            let _guard = jcode_env::EnvVarGuard::set(name, "1");
            assert!(isolated());
            assert!(MobileCloudPlan::configured().unwrap().is_none());
        }
    }

    #[test]
    fn mobile_plan_needs_private_explicit_choice_and_exact_model() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("mobile-cloud-plan.json");
        assert!(MobileCloudPlan::read(&file)?.is_none());
        let model = catalog::default_model().id;
        let valid =
            serde_json::json!({"account_id":"mobile-user", "model":model, "use_jcode_plan":true});
        std::fs::write(&file, valid.to_string())?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))?;
        assert!(MobileCloudPlan::read(&file).is_err());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
        assert_eq!(MobileCloudPlan::read(&file)?.unwrap().model(), model);
        let link = dir.path().join("link");
        symlink(&file, &link)?;
        assert!(MobileCloudPlan::read(&link).is_err());
        for (key, v) in [
            ("model", serde_json::json!(format!("{model}@other"))),
            ("use_jcode_plan", false.into()),
            ("account_id", "".into()),
            ("provider", "other".into()),
        ] {
            let mut bad = valid.clone();
            bad[key] = v;
            std::fs::write(&file, bad.to_string())?;
            assert!(MobileCloudPlan::read(&file).is_err());
        }
        std::fs::write(&file, vec![b' '; 4097])?;
        assert!(MobileCloudPlan::read(&file).is_err());
        Ok(())
    }
}
