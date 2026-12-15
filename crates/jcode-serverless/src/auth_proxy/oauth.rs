//! Refresh credentials live only in the auth proxy. Never consult process-global
//! provider credentials, and never let a completed refresh resurrect a logged-out slot.
use super::*;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OAuthCredential {
    provider: String,
    refresh_token: String,
    pub(super) expires_at_unix_ms: u64,
    #[serde(default)]
    pub(super) account_id: Option<String>,
    #[serde(default)]
    pub(super) id_token: Option<String>,
    #[serde(skip)]
    pub(super) rejected: bool,
    #[serde(skip)]
    pub(super) retry_after_unix_ms: u64,
}

impl Drop for OAuthCredential {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.refresh_token.zeroize();
    }
}

impl OAuthCredential {
    pub(super) fn refresh_fingerprint(&self) -> String {
        hex::encode(Sha256::digest(self.refresh_token.as_bytes()))
    }
}

pub(super) fn validate_oauth(
    oauth: &HashMap<String, OAuthCredential>,
    credentials: &HashMap<String, String>,
) -> Result<()> {
    for (slot, credential) in oauth {
        anyhow::ensure!(
            credentials.contains_key(slot),
            "OAuth slot missing credential"
        );
        anyhow::ensure!(
            matches!(credential.provider.as_str(), "anthropic" | "openai"),
            "unsupported OAuth provider"
        );
        anyhow::ensure!(
            slot.split('#').next() == Some(credential.provider.as_str()),
            "OAuth provider mismatch"
        );
        anyhow::ensure!(
            !credential.refresh_token.trim().is_empty(),
            "empty refresh token"
        );
        anyhow::ensure!(credential.expires_at_unix_ms > 0, "missing OAuth expiry");
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct RefreshResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
}

impl TenantSecretVault {
    pub async fn refreshed_credential(
        &self,
        tenant: &str,
        slot: &str,
        rejected_secret: Option<&str>,
    ) -> Result<Option<serde_json::Value>> {
        let locks = self.tenant_locks(tenant);
        let _read = locks.snapshot.read().await;
        self.refresh_inner(&locks, tenant, slot, rejected_secret)
            .await?;
        Ok(self.credential_snapshot(tenant, slot))
    }

    pub(super) async fn refreshed_secret(
        &self,
        tenant: &str,
        slot: &str,
    ) -> Result<Option<SecretString>> {
        let locks = self.tenant_locks(tenant);
        let _read = locks.snapshot.read().await;
        self.refresh_inner(&locks, tenant, slot, None).await?;
        Ok(self.get(tenant, slot))
    }

    async fn refresh_inner(
        &self,
        locks: &TenantLocks,
        tenant: &str,
        slot: &str,
        rejected_secret: Option<&str>,
    ) -> Result<()> {
        self.flush_pending()?;
        let key = crate::isolation::credential_key(tenant, slot);
        if !self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .oauth
            .contains_key(&key)
        {
            return Ok(());
        }
        // All gateway generations share a slot lock within this snapshot.
        // An import can retire it only after every reader and waiter leaves.
        let lock = locks.slot(slot);
        let _guard = lock.lock().await;
        let (credential, revision) = {
            let state = self.state.read().unwrap_or_else(|e| e.into_inner());
            let Some(credential) = state.oauth.get(&key) else {
                return Ok(());
            };
            let now = now_unix_s().saturating_mul(1000);
            anyhow::ensure!(!credential.rejected, "OAuth login required");
            let force = rejected_secret.is_some_and(|rejected| {
                state
                    .secrets
                    .get(&key)
                    .is_some_and(|current| ct_eq(rejected.as_bytes(), current.expose().as_bytes()))
            });
            if rejected_secret.is_some() && !force {
                return Ok(());
            }
            if !force && credential.expires_at_unix_ms > now.saturating_add(60_000) {
                return Ok(());
            }
            if credential.retry_after_unix_ms > now {
                anyhow::ensure!(
                    credential.expires_at_unix_ms > now,
                    "OAuth renewal cooling down"
                );
                return Ok(());
            }
            (
                credential.clone(),
                state.revisions.get(tenant).copied().unwrap_or(0),
            )
        };
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let request = match credential.provider.as_str() {
            "anthropic" => client.post("https://platform.claude.com/v1/oauth/token").json(&serde_json::json!({
                "grant_type":"refresh_token", "refresh_token":credential.refresh_token,
                "client_id":"9d1c250a-e61b-44d9-88ed-5944d1962f5e",
                "scope":"user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload"
            })),
            "openai" => client.post("https://auth.openai.com/oauth/token").form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", credential.refresh_token.as_str()),
                ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
            ]),
            _ => bail!("unsupported OAuth provider"),
        };
        // Never put provider response text or tokens in errors or logs.
        let outcome = async {
            let response = request.send().await.map_err(|_| false)?;
            let status = response.status();
            if !status.is_success() {
                let body: serde_json::Value = response.json().await.map_err(|_| false)?;
                let code = body["error"]
                    .as_str()
                    .or_else(|| body["error"]["code"].as_str());
                return Err(matches!(
                    code,
                    Some("invalid_grant" | "refresh_token_invalidated" | "invalid_refresh_token")
                ));
            }
            let tokens: RefreshResponse = response.json().await.map_err(|_| false)?;
            if tokens.access_token.trim().is_empty()
                || tokens.expires_in == 0
                || tokens
                    .refresh_token
                    .as_ref()
                    .is_some_and(|s| s.trim().is_empty())
            {
                return Err(false);
            }
            Ok(tokens)
        }
        .await;
        self.commit_refresh(&key, revision, &credential, outcome)
    }

    fn commit_refresh(
        &self,
        key: &(String, String),
        revision: u64,
        observed: &OAuthCredential,
        outcome: std::result::Result<RefreshResponse, bool>,
    ) -> Result<()> {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        anyhow::ensure!(
            state.revisions.get(&key.0).copied().unwrap_or(0) == revision,
            "vault changed during renewal"
        );
        let Some(current) = state.oauth.get_mut(key) else {
            bail!("OAuth slot removed during renewal")
        };
        anyhow::ensure!(
            ct_eq(
                current.refresh_token.as_bytes(),
                observed.refresh_token.as_bytes()
            ),
            "OAuth credential changed during renewal"
        );
        let now = now_unix_s().saturating_mul(1000);
        match outcome {
            Ok(tokens) => {
                if let Some(refresh) = tokens.refresh_token {
                    use zeroize::Zeroize;
                    current.refresh_token.zeroize();
                    current.refresh_token = refresh;
                }
                current.expires_at_unix_ms =
                    now.saturating_add(tokens.expires_in.saturating_mul(1000));
                current.retry_after_unix_ms = 0;
                state
                    .secrets
                    .insert(key.clone(), SecretString::new(tokens.access_token));
                // Routing revision describes identity/policy, not token generation.
                // A remote rotation cannot be rolled back. Keep it in memory if
                // disk fails, fail this request closed, and retry the durable
                // write before serving any later credential.
                self.persist_rotated_state(&state)
            }
            Err(permanent) => {
                current.rejected = permanent;
                current.retry_after_unix_ms = now.saturating_add(30_000);
                let valid = !permanent && current.expires_at_unix_ms > now;
                self.persist_rotated_state(&state)?;
                anyhow::ensure!(valid, "OAuth renewal failed");
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credential() -> OAuthCredential {
        OAuthCredential {
            provider: "anthropic".into(),
            refresh_token: "refresh-canary".into(),
            expires_at_unix_ms: 1,
            account_id: None,
            id_token: None,
            rejected: false,
            retry_after_unix_ms: 0,
        }
    }
    fn prepare(vault: &TenantSecretVault, tenant: &str) -> ((String, String), OAuthCredential) {
        let key = (tenant.to_string(), "anthropic".to_string());
        let value = credential();
        let mut state = vault.state.write().unwrap();
        state.oauth.insert(key.clone(), value.clone());
        state
            .secrets
            .insert(key.clone(), SecretString::new("old-access"));
        state.revisions.insert(tenant.to_string(), 1);
        (key, value)
    }
    fn success() -> std::result::Result<RefreshResponse, bool> {
        Ok(RefreshResponse {
            access_token: "new-access".into(),
            refresh_token: Some("new-refresh".into()),
            expires_in: 3600,
        })
    }

    #[test]
    fn rotation_is_atomic_and_does_not_cross_tenants_or_change_policy_revision() {
        let vault = TenantSecretVault::new();
        let (a, observed) = prepare(&vault, "tenant-a");
        let (b, _) = prepare(&vault, "tenant-b");
        vault.commit_refresh(&a, 1, &observed, success()).unwrap();
        assert_eq!(vault.get(&a.0, &a.1).unwrap().expose(), "new-access");
        assert_eq!(vault.get(&b.0, &b.1).unwrap().expose(), "old-access");
        let state = vault.state.read().unwrap();
        assert_eq!(state.oauth[&a].refresh_token, "new-refresh");
        assert_eq!(state.revisions[&a.0], 1);
        assert!(
            !vault
                .routing_snapshot(&a.0)
                .to_string()
                .contains("refresh-canary")
        );
    }

    #[test]
    fn late_refresh_cannot_resurrect_logged_out_or_replaced_credentials() {
        let vault = TenantSecretVault::new();
        let (key, observed) = prepare(&vault, "tenant-a");
        vault.insert(
            &TenantId::remote("tenant-a").unwrap(),
            "anthropic",
            SecretString::new("replacement"),
        );
        assert!(vault.commit_refresh(&key, 1, &observed, success()).is_err());
        assert_eq!(vault.get(&key.0, &key.1).unwrap().expose(), "replacement");
        assert!(!vault.state.read().unwrap().oauth.contains_key(&key));
    }

    #[tokio::test]
    async fn permanent_rejection_blocks_retries_and_expired_transient_failure_fails_closed() {
        let vault = TenantSecretVault::new();
        let (key, observed) = prepare(&vault, "tenant-a");
        assert!(vault.commit_refresh(&key, 1, &observed, Err(true)).is_err());
        assert!(vault.refreshed_secret(&key.0, &key.1).await.is_err());
        let (key, observed) = prepare(&vault, "tenant-b");
        assert!(
            vault
                .commit_refresh(&key, 1, &observed, Err(false))
                .is_err()
        );
        assert!(vault.refreshed_secret(&key.0, &key.1).await.is_err());
    }

    #[test]
    fn oauth_metadata_requires_exact_existing_provider_slot() {
        let credentials = HashMap::from([("anthropic".into(), "access".into())]);
        assert!(
            validate_oauth(
                &HashMap::from([("anthropic".into(), credential())]),
                &credentials
            )
            .is_ok()
        );
        assert!(
            validate_oauth(
                &HashMap::from([("openai".into(), credential())]),
                &credentials
            )
            .is_err()
        );
    }

    #[test]
    fn repeated_local_upload_preserves_rotated_token_but_new_login_replaces_it() {
        let vault = TenantSecretVault::new();
        let tenant = TenantId::remote("reimport-tenant").unwrap();
        let upload = |refresh: &str| -> VaultImport {
            serde_json::from_value(serde_json::json!({
                "credentials":{"anthropic":"original-access"},
                "oauth_credentials":{"anthropic":{"provider":"anthropic","refresh_token":refresh,"expires_at_unix_ms":1}},
                "routing":{"version":1,"routes":[{"slot":"anthropic","provider":"anthropic","account_key":"claude:personal"}]}
            })).unwrap()
        };
        vault.import(&tenant, upload("original-refresh")).unwrap();
        let key = (tenant.as_key().to_string(), "anthropic".to_string());
        let observed = vault.state.read().unwrap().oauth[&key].clone();
        vault.commit_refresh(&key, 1, &observed, success()).unwrap();
        vault.import(&tenant, upload("original-refresh")).unwrap();
        assert_eq!(
            vault.get(tenant.as_key(), "anthropic").unwrap().expose(),
            "new-access"
        );
        assert_eq!(
            vault.state.read().unwrap().oauth[&key].refresh_token,
            "new-refresh"
        );
        vault
            .import(&tenant, upload("fresh-login-refresh"))
            .unwrap();
        assert_eq!(
            vault.get(tenant.as_key(), "anthropic").unwrap().expose(),
            "original-access"
        );
        assert_eq!(
            vault.state.read().unwrap().oauth[&key].refresh_token,
            "fresh-login-refresh"
        );
    }

    #[tokio::test]
    async fn concurrent_rejected_old_access_reuses_rotated_snapshot_without_network() {
        let vault = TenantSecretVault::new();
        let (key, observed) = prepare(&vault, "tenant-concurrent");
        vault.commit_refresh(&key, 1, &observed, success()).unwrap();
        let (a, b) = tokio::join!(
            vault.refreshed_credential(&key.0, &key.1, Some("old-access")),
            vault.refreshed_credential(&key.0, &key.1, Some("old-access"))
        );
        assert_eq!(a.unwrap().unwrap()["secret"], "new-access");
        assert_eq!(b.unwrap().unwrap()["secret"], "new-access");
    }

    #[test]
    fn rotated_refresh_and_rejection_survive_restart_and_concurrent_other_tenant_import() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.json");
        let vault = TenantSecretVault::open(&path).unwrap();
        let (key, observed) = prepare(&vault, "rotation-tenant");
        let concurrent = vault.clone();
        let thread = std::thread::spawn(move || {
            let tenant = TenantId::remote("concurrent-tenant").unwrap();
            concurrent
                .import(
                    &tenant,
                    VaultImport::Legacy(HashMap::from([("openai".into(), "other-secret".into())])),
                )
                .unwrap();
        });
        vault.commit_refresh(&key, 1, &observed, success()).unwrap();
        thread.join().unwrap();
        let observed = vault.state.read().unwrap().oauth[&key].clone();
        assert!(vault.commit_refresh(&key, 1, &observed, Err(true)).is_err());
        drop(vault);
        let restored = TenantSecretVault::open(&path).unwrap();
        assert_eq!(
            restored
                .get("rotation-tenant", "anthropic")
                .unwrap()
                .expose(),
            "new-access"
        );
        assert_eq!(
            restored
                .get("concurrent-tenant", "openai")
                .unwrap()
                .expose(),
            "other-secret"
        );
        let state = restored.state.read().unwrap();
        assert_eq!(state.oauth[&key].refresh_token, "new-refresh");
        assert!(state.oauth[&key].rejected);
    }

    #[test]
    fn persistence_failure_keeps_irreversible_rotation_in_memory_and_retries_before_use() {
        let directory = tempfile::tempdir().unwrap();
        let parent = directory.path().join("store");
        std::fs::create_dir(&parent).unwrap();
        let path = parent.join("vault.json");
        let vault = TenantSecretVault::open(&path).unwrap();
        let (key, observed) = prepare(&vault, "rotation-tenant");
        let displaced = directory.path().join("displaced");
        std::fs::rename(&parent, &displaced).unwrap();
        assert!(vault.commit_refresh(&key, 1, &observed, success()).is_err());
        assert_eq!(
            vault.state.read().unwrap().oauth[&key].refresh_token,
            "new-refresh"
        );
        assert!(
            vault.get(&key.0, &key.1).is_none(),
            "failed durability must block use"
        );
        std::fs::rename(&displaced, &parent).unwrap();
        assert_eq!(vault.get(&key.0, &key.1).unwrap().expose(), "new-access");
        drop(vault);
        let restored = TenantSecretVault::open(&path).unwrap();
        assert_eq!(
            restored.state.read().unwrap().oauth[&key].refresh_token,
            "new-refresh"
        );
    }
}
