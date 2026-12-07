//! Atomic tenant credential/policy snapshots. Legacy uploads never authorize
//! alternate billing identities merely by placing secrets in the vault.

use super::*;
use jcode_provider_core::VaultRoutingManifest;

#[derive(Default, Clone)]
pub(super) struct VaultState {
    pub secrets: HashMap<(String, String), SecretString>,
    pub routing: HashMap<String, VaultRoutingManifest>,
    pub revisions: HashMap<String, u64>,
    pub oauth: HashMap<(String, String), super::oauth::OAuthCredential>,
    pub import_origins: HashMap<(String, String), (String, String)>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub(super) enum VaultImport {
    Snapshot {
        credentials: HashMap<String, String>,
        routing: VaultRoutingManifest,
        #[serde(default)]
        oauth_credentials: HashMap<String, super::oauth::OAuthCredential>,
    },
    Legacy(HashMap<String, String>),
}

impl TenantSecretVault {
    pub(super) fn import(&self, tenant: &TenantId, request: VaultImport) -> Result<usize> {
        let (mut credentials, routing, mut oauth) = match request {
            VaultImport::Snapshot {
                credentials,
                routing,
                oauth_credentials,
            } => {
                validate_manifest(&routing, &credentials)?;
                super::oauth::validate_oauth(&oauth_credentials, &credentials)?;
                (credentials, Some(routing), oauth_credentials)
            }
            VaultImport::Legacy(credentials) => (credentials, None, HashMap::new()),
        };
        anyhow::ensure!(credentials.len() <= 256, "too many vault credentials");
        let tenant = tenant.as_key().to_string();
        let mut stored = self.state.write().unwrap_or_else(|e| e.into_inner());
        let mut state = stored.clone();
        let mut origins = Vec::new();
        for (slot, incoming) in &mut oauth {
            let key = (tenant.clone(), slot.clone());
            let origin = (
                hex::encode(Sha256::digest(credentials[slot].as_bytes())),
                incoming.refresh_fingerprint(),
            );
            let same_identity =
                routing
                    .as_ref()
                    .and_then(|manifest| manifest.routes.iter().find(|route| route.slot == *slot))
                    .zip(state.routing.get(&tenant).and_then(|manifest| {
                        manifest.routes.iter().find(|route| route.slot == *slot)
                    }))
                    .is_some_and(|(new, old)| {
                        new.account_key == old.account_key && new.provider == old.provider
                    });
            if same_identity
                && state.import_origins.get(&key) == Some(&origin)
                && let (Some(current), Some(secret)) =
                    (state.oauth.get(&key), state.secrets.get(&key))
            {
                *incoming = current.clone();
                credentials.insert(slot.clone(), secret.expose().to_string());
            }
            origins.push((key, origin));
        }
        state
            .import_origins
            .retain(|(owner, _), _| owner != &tenant);
        state.import_origins.extend(origins);
        // A complete policy snapshot replaces old slots so logout, exclusion,
        // or a changed slot order cannot leave a stale credential selectable.
        if routing.is_some() {
            state.secrets.retain(|(owner, _), _| owner != &tenant);
        }
        state.oauth.retain(|(owner, _), _| owner != &tenant);
        for (slot, credential) in oauth {
            state.oauth.insert((tenant.clone(), slot), credential);
        }
        let mut count = 0;
        for (slot, secret) in credentials {
            if !slot.trim().is_empty() && !secret.trim().is_empty() {
                state
                    .secrets
                    .insert((tenant.clone(), slot), SecretString::new(secret));
                count += 1;
            }
        }
        match routing {
            Some(routing) => {
                state.routing.insert(tenant.clone(), routing);
            }
            None => {
                state.routing.remove(&tenant);
            }
        }
        let revision = state.revisions.entry(tenant).or_default();
        *revision = revision.saturating_add(1);
        self.persist_state(&state)?;
        *stored = state;
        Ok(count)
    }

    pub fn routing_snapshot(&self, tenant: &str) -> serde_json::Value {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        serde_json::json!({
            "routing": state.routing.get(tenant),
            "routing_revision": state.revisions.get(tenant).copied().unwrap_or(0),
        })
    }

    pub(super) fn credential_snapshot(
        &self,
        tenant: &str,
        slot: &str,
    ) -> Option<serde_json::Value> {
        if let Err(err) = self.flush_pending() {
            eprintln!("auth proxy vault flush failed: {err}");
            return None;
        }
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        if !self.persistence_ready() {
            return None;
        }
        let secret = state.secrets.get(&(tenant.to_string(), slot.to_string()))?;
        Some(serde_json::json!({
            "secret": secret.expose(),
            "expires_at_unix_ms": state.oauth.get(&(tenant.to_string(), slot.to_string())).map(|o| o.expires_at_unix_ms),
            "account_id": state.oauth.get(&(tenant.to_string(), slot.to_string())).and_then(|o| o.account_id.as_deref()),
            "id_token": state.oauth.get(&(tenant.to_string(), slot.to_string())).and_then(|o| o.id_token.as_deref()),
            "routing_revision": state.revisions.get(tenant).copied().unwrap_or(0),
        }))
    }
}

pub(super) fn validate_manifest(
    manifest: &VaultRoutingManifest,
    credentials: &HashMap<String, String>,
) -> Result<()> {
    anyhow::ensure!(
        manifest.version == 1,
        "unsupported vault routing policy version"
    );
    anyhow::ensure!(
        manifest.routes.len() == credentials.len(),
        "routing snapshot must describe every credential"
    );
    let mut slots = std::collections::HashSet::new();
    for route in &manifest.routes {
        anyhow::ensure!(slots.insert(&route.slot), "duplicate routing slot");
        anyhow::ensure!(
            !route.account_key.trim().is_empty(),
            "missing routing identity"
        );
        anyhow::ensure!(
            credentials
                .get(&route.slot)
                .is_some_and(|s| !s.trim().is_empty()),
            "routing credential missing"
        );
        anyhow::ensure!(
            route.slot.split('#').next() == Some(route.provider.as_str()),
            "routing provider mismatch"
        );
        anyhow::ensure!(
            !route.provider.is_empty() && !route.provider.contains(['#', ':', '/', '\\']),
            "invalid routing provider"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn request(addr: SocketAddr, grant: Option<&str>, path: &str, body: &str) -> String {
        let mut socket = TcpStream::connect(addr).await.unwrap();
        let auth = grant
            .map(|g| format!("{GRANT_HEADER}: {g}\r\n"))
            .unwrap_or_default();
        let method = if body.is_empty() { "GET" } else { "POST" };
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        response
    }

    #[tokio::test]
    async fn http_policy_upload_is_authenticated_and_revision_matches_credential() {
        let vault = TenantSecretVault::new();
        let signer = TenantGrantSigner::new(SecretString::new("routing-test-signer"));
        let tenant = TenantId::remote("routing-http").unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1:1".parse().unwrap(),
            signer,
            vault,
        )
        .await
        .unwrap();
        let body = serde_json::json!({
            "credentials":{"anthropic":"routing-test-canary"},
            "routing":{"version":1,"failover_enabled":true,"routes":[{
                "slot":"anthropic","account_key":"claude:test","provider":"anthropic",
                "auto_switch":true,"priority":1
            }]}
        })
        .to_string();
        let denied = request(proxy.addr(), None, "/v1/vault/import", &body).await;
        assert!(denied.starts_with("HTTP/1.1 403"));
        let imported = request(
            proxy.addr(),
            Some(grant.expose()),
            "/v1/vault/import",
            &body,
        )
        .await;
        assert!(imported.starts_with("HTTP/1.1 200"), "{imported}");
        let policy = request(proxy.addr(), Some(grant.expose()), "/v1/vault/routing", "").await;
        assert!(policy.starts_with("HTTP/1.1 200"), "{policy}");
        assert!(!policy.contains("routing-test-canary"));
        let policy: serde_json::Value =
            serde_json::from_str(policy.split_once("\r\n\r\n").unwrap().1).unwrap();
        let credential = request(
            proxy.addr(),
            Some(grant.expose()),
            "/v1/vault/credential",
            "",
        )
        .await;
        let credential: serde_json::Value =
            serde_json::from_str(credential.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(policy["routing_revision"], credential["routing_revision"]);
        assert_eq!(credential["secret"], "routing-test-canary");
        assert_eq!(policy["routing"]["routes"][0]["account_key"], "claude:test");
    }

    fn snapshot(slot: &str, key: &str) -> VaultImport {
        let manifest = serde_json::from_value(serde_json::json!({
            "version":1,"failover_enabled":true,"routes":[{
                "slot":slot,"account_key":key,"provider":"anthropic",
                "priority":1,"auto_switch":true,"known_exhausted":false,
                "known_available":false,"unavailable_until_unix_ms":null
            }]
        }))
        .unwrap();
        VaultImport::Snapshot {
            credentials: HashMap::from([(slot.to_string(), "canary".to_string())]),
            routing: manifest,
            oauth_credentials: HashMap::new(),
        }
    }

    #[test]
    fn snapshots_are_tenant_scoped_atomic_and_replace_stale_slots() {
        let vault = TenantSecretVault::new();
        let a = TenantId::remote("routing-a").unwrap();
        let b = TenantId::remote("routing-b").unwrap();
        vault.import(&a, snapshot("anthropic", "claude:a")).unwrap();
        vault.import(&b, snapshot("anthropic", "claude:b")).unwrap();
        let before = vault.routing_snapshot(a.as_key())["routing_revision"].clone();
        vault
            .import(&a, snapshot("anthropic#2", "claude:a2"))
            .unwrap();
        assert!(vault.get(a.as_key(), "anthropic").is_none());
        assert!(vault.get(b.as_key(), "anthropic").is_some());
        assert_ne!(
            before,
            vault.routing_snapshot(a.as_key())["routing_revision"]
        );
        assert_eq!(
            vault.routing_snapshot(b.as_key())["routing"]["routes"][0]["account_key"],
            "claude:b"
        );
        assert!(
            !vault
                .routing_snapshot(a.as_key())
                .to_string()
                .contains("canary")
        );
    }

    #[test]
    fn legacy_upload_revokes_stale_policy_and_invalid_snapshot_changes_nothing() {
        let vault = TenantSecretVault::new();
        let a = TenantId::remote("routing-a").unwrap();
        vault.import(&a, snapshot("anthropic", "claude:a")).unwrap();
        let before = vault.routing_snapshot(a.as_key());
        assert!(vault.import(&a, snapshot("openai", "claude:a")).is_err());
        assert_eq!(before, vault.routing_snapshot(a.as_key()));
        vault
            .import(&a, VaultImport::Legacy(HashMap::new()))
            .unwrap();
        assert!(vault.routing_snapshot(a.as_key())["routing"].is_null());
    }

    #[test]
    fn empty_snapshot_removes_logged_out_secrets_and_legacy_mutation_revokes_policy() {
        let vault = TenantSecretVault::new();
        let tenant = TenantId::remote("routing-logout").unwrap();
        vault
            .import(&tenant, snapshot("anthropic", "claude:a"))
            .unwrap();
        vault.insert(&tenant, "anthropic", SecretString::new("replacement"));
        assert!(vault.routing_snapshot(tenant.as_key())["routing"].is_null());
        vault
            .import(
                &tenant,
                VaultImport::Snapshot {
                    credentials: HashMap::new(),
                    routing: VaultRoutingManifest::default(),
                    oauth_credentials: HashMap::new(),
                },
            )
            .unwrap();
        assert!(vault.providers_for(tenant.as_key()).is_empty());
    }

    #[test]
    fn mixed_oauth_and_api_credentials_can_share_local_pool_key() {
        let credentials = HashMap::from([
            ("gemini".into(), "oauth-canary".into()),
            ("gemini#2".into(), "api-canary".into()),
        ]);
        let manifest: VaultRoutingManifest = serde_json::from_value(serde_json::json!({
            "version":1,"failover_enabled":true,"routes":[
                {"slot":"gemini","account_key":"gemini","provider":"gemini","auto_switch":true},
                {"slot":"gemini#2","account_key":"gemini","provider":"gemini","auto_switch":false}
            ]
        }))
        .unwrap();
        assert!(validate_manifest(&manifest, &credentials).is_ok());
        let mut duplicate_slot = manifest;
        duplicate_slot.routes[1].slot = "gemini".into();
        assert!(validate_manifest(&duplicate_slot, &credentials).is_err());
    }
}
