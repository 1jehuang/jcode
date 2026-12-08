//! Local-client grant renewal. Clones share one renewal lock and never re-upload
//! stale credential snapshots or mutate process-global serverless state.
use super::*;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
pub(super) struct GrantLifecycle {
    gateway_url: String,
    provider: String,
    tenant_id: String,
    current: Arc<Mutex<HashMap<String, CurrentGrant>>>,
}

struct CurrentGrant {
    token: String,
    expires_at: u64,
    retry_after: u64,
}

fn expiry(token: &str) -> Option<u64> {
    let Ok(timestamp) = token.rsplit_once('.')?.0.rsplit_once(':')?.1.parse() else {
        return None;
    };
    Some(timestamp)
}

impl GrantLifecycle {
    pub(super) fn new(
        gateway_url: String,
        initial_grant: String,
        provider: String,
        tenant_id: String,
    ) -> Self {
        let expires_at = expiry(&initial_grant).unwrap_or(0);
        let mut current = HashMap::new();
        current.insert(
            provider.clone(),
            CurrentGrant {
                token: initial_grant,
                expires_at,
                retry_after: 0,
            },
        );
        Self {
            gateway_url,
            provider,
            tenant_id,
            current: Arc::new(Mutex::new(current)),
        }
    }

    pub(super) async fn grant(&self) -> Result<String> {
        self.grant_for(&self.provider).await
    }

    /// Grants are bound to one provider, so a model switch that lands on a
    /// different provider must exchange a matching grant before the turn.
    pub(super) async fn grant_for(&self, provider: &str) -> Result<String> {
        let gateway_url = self.gateway_url.clone();
        let provider = provider.to_string();
        self.grant_with(&provider, || async {
            let account_token = crate::subscription_catalog::configured_api_key()
                .context("Local account sign-in required to renew serverless grant")?;
            // Empty credentials are intentional: renewal must not overwrite the
            // proxy's newer rotated OAuth credentials or selected routing policy.
            exchange_grant(&gateway_url, &account_token, &provider, HashMap::new()).await
        })
        .await
    }

    async fn grant_with<F, Fut>(&self, provider: &str, renew: F) -> Result<String>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<GrantExchange>>,
    {
        let mut current = self.current.lock().await;
        let now = now_unix_s();
        if let Some(entry) = current.get(provider)
            && entry.expires_at > now.saturating_add(60)
        {
            return Ok(entry.token.clone());
        }
        if let Some(entry) = current.get(provider)
            && entry.retry_after > now
        {
            anyhow::ensure!(
                entry.expires_at > now,
                "Serverless grant renewal unavailable"
            );
            return Ok(entry.token.clone());
        }
        let refreshed = match renew().await {
            Ok(value) => value,
            Err(_) => {
                let retry_after = now_unix_s().saturating_add(10);
                if let Some(entry) = current.get_mut(provider) {
                    entry.retry_after = retry_after;
                    anyhow::ensure!(
                        entry.expires_at > now_unix_s(),
                        "Serverless grant renewal unavailable"
                    );
                    return Ok(entry.token.clone());
                }
                anyhow::bail!("Serverless grant renewal unavailable");
            }
        };
        // Never silently attach an existing session to a different local login.
        anyhow::ensure!(
            refreshed.tenant_id == self.tenant_id && refreshed.provider == provider,
            "Serverless grant renewal identity changed"
        );
        let expires_at = expiry(&refreshed.grant).context("Malformed renewed serverless grant")?;
        anyhow::ensure!(
            expires_at > now_unix_s().saturating_add(60),
            "Renewed serverless grant expires too soon"
        );
        current.insert(
            provider.to_string(),
            CurrentGrant {
                token: refreshed.grant,
                expires_at,
                retry_after: 0,
            },
        );
        Ok(current[provider].token.clone())
    }
}

/// Collect refresh metadata only for explicit OAuth routes whose access token
/// exactly matches the snapshot being uploaded. This runs on the user's local
/// client, never in a tenant runtime. API-key routes and stale snapshots cannot
/// accidentally acquire a different account's refresh credentials.
pub(super) fn collect_oauth_credentials(
    credentials: &HashMap<String, String>,
    routing: &jcode_provider_core::VaultRoutingManifest,
) -> HashMap<String, serde_json::Value> {
    fn optional_metadata<T>(result: anyhow::Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(_) => {
                crate::logging::debug("Serverless OAuth refresh metadata unavailable");
                None
            }
        }
    }
    collect_oauth_with(credentials, routing, |kind, label| match kind {
        "claude" => optional_metadata(crate::auth::claude::load_credentials_for_account(label))
            .map(|c| (c.access_token, c.refresh_token, c.expires_at, None, None)),
        "openai" => {
            optional_metadata(crate::auth::codex::load_credentials_for_account(label)).map(|c| {
                (
                    c.access_token,
                    c.refresh_token,
                    c.expires_at.unwrap_or(0),
                    c.account_id,
                    c.id_token,
                )
            })
        }
        _ => None,
    })
}

fn collect_oauth_with(
    credentials: &HashMap<String, String>,
    routing: &jcode_provider_core::VaultRoutingManifest,
    mut load: impl FnMut(&str, &str) -> Option<(String, String, i64, Option<String>, Option<String>)>,
) -> HashMap<String, serde_json::Value> {
    let mut metadata = HashMap::new();
    for route in &routing.routes {
        let Some(uploaded) = credentials.get(&route.slot) else {
            continue;
        };
        let Some((kind, label)) = route.account_key.split_once(':') else {
            continue;
        };
        if !matches!(
            (kind, route.provider.as_str()),
            ("claude", "anthropic") | ("openai", "openai")
        ) {
            continue;
        }
        let Some((access_token, refresh_token, expires_at, account_id, id_token)) =
            load(kind, label)
        else {
            continue;
        };
        if access_token == *uploaded && !refresh_token.trim().is_empty() {
            metadata.insert(
                route.slot.clone(),
                serde_json::json!({
                    "provider": route.provider,
                    "refresh_token": refresh_token,
                    "expires_at_unix_ms": u64::try_from(expires_at).unwrap_or(0),
                    "account_id": account_id,
                    "id_token": id_token,
                }),
            );
        }
    }
    metadata
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    fn exchange(tenant: &str) -> GrantExchange {
        GrantExchange {
            tenant_id: tenant.into(),
            provider: "openai".into(),
            grant: format!("tenant:openai:{}.signature", now_unix_s() + 3600),
            expires_in: 3600,
            imported_providers: 0,
            stored_providers: vec![],
        }
    }
    #[tokio::test]
    async fn concurrent_clones_renew_once() {
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            "tenant:openai:1.signature".into(),
            "openai".into(),
            "tenant".into(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..16 {
            let lifecycle = lifecycle.clone();
            let calls = calls.clone();
            tasks.push(tokio::spawn(async move {
                lifecycle
                    .grant_with("openai", || async {
                        calls.fetch_add(1, Ordering::SeqCst);
                        tokio::task::yield_now().await;
                        Ok(exchange("tenant"))
                    })
                    .await
                    .unwrap()
            }));
        }
        for task in tasks {
            assert!(task.await.unwrap().contains("signature"));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn changed_identity_does_not_replace_existing_grant() {
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            "tenant:openai:1.signature".into(),
            "openai".into(),
            "tenant".into(),
        );
        assert!(
            lifecycle
                .grant_with("openai", || async { Ok(exchange("other")) })
                .await
                .is_err()
        );
        assert_eq!(
            lifecycle.current.lock().await["openai"].token,
            "tenant:openai:1.signature"
        );
    }
    #[tokio::test]
    async fn switched_provider_exchanges_matching_grant() {
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            "tenant:openai:1.signature".into(),
            "openai".into(),
            "tenant".into(),
        );
        assert_eq!(
            lifecycle
                .grant_with("anthropic", || async {
                    Ok(GrantExchange {
                        tenant_id: "tenant".into(),
                        provider: "anthropic".into(),
                        grant: format!("tenant:anthropic:{}.signature", now_unix_s() + 3600),
                        expires_in: 3600,
                        imported_providers: 0,
                        stored_providers: vec![],
                    })
                })
                .await
                .unwrap(),
            lifecycle.current.lock().await["anthropic"].token
        );
        // The original provider grant is untouched by the switch.
        assert_eq!(
            lifecycle.current.lock().await["openai"].token,
            "tenant:openai:1.signature"
        );
        assert!(
            lifecycle
                .grant_with("anthropic", || async {
                    panic!("cached switched grant must be reused")
                })
                .await
                .is_ok()
        );
    }
    #[tokio::test]
    async fn transient_failure_preserves_valid_grant_and_backs_off() {
        let token = format!("tenant:openai:{}.signature", now_unix_s() + 30);
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            token.clone(),
            "openai".into(),
            "tenant".into(),
        );
        assert_eq!(
            lifecycle
                .grant_with("openai", || async {
                    anyhow::bail!("private upstream error")
                })
                .await
                .unwrap(),
            token
        );
        assert_eq!(
            lifecycle
                .grant_with("openai", || async { panic!("must back off") })
                .await
                .unwrap(),
            token
        );
    }
    #[test]
    fn expiry_is_strict_and_uses_last_payload_component() {
        assert_eq!(expiry("tenant:openai:123.signature"), Some(123));
        assert_eq!(expiry("bad"), None);
        assert_eq!(expiry("tenant:openai:bad.signature"), None);
    }
    #[test]
    fn metadata_only_follows_exact_uploaded_oauth_identity() {
        let routing = serde_json::from_value(serde_json::json!({
            "version":1,"failover_enabled":true,"routes":[
                {"slot":"anthropic","account_key":"claude:a","provider":"anthropic"},
                {"slot":"anthropic#2","account_key":"claude:b","provider":"anthropic"},
                {"slot":"anthropic#3","account_key":"anthropic-api","provider":"anthropic"}
            ]
        }))
        .unwrap();
        let credentials = HashMap::from([
            ("anthropic".into(), "current-a".into()),
            ("anthropic#2".into(), "stale-b".into()),
            ("anthropic#3".into(), "api-key".into()),
        ]);
        let metadata = collect_oauth_with(&credentials, &routing, |kind, label| {
            assert_eq!(kind, "claude");
            Some((
                format!("current-{label}"),
                format!("refresh-{label}"),
                123_000,
                None,
                None,
            ))
        });
        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata["anthropic"]["refresh_token"], "refresh-a");
        assert_eq!(metadata["anthropic"]["expires_at_unix_ms"], 123_000);
    }

    #[test]
    fn openai_identity_metadata_is_bound_to_uploaded_access_token() {
        let routing = serde_json::from_value(serde_json::json!({
            "version":1,"routes":[{"slot":"openai","account_key":"openai:work","provider":"openai"}]
        }))
        .unwrap();
        let credentials = HashMap::from([("openai".into(), "selected-access".into())]);
        let metadata = collect_oauth_with(&credentials, &routing, |kind, label| {
            assert_eq!((kind, label), ("openai", "work"));
            Some((
                "selected-access".into(),
                "selected-refresh".into(),
                123_000,
                Some("selected-account".into()),
                Some("selected-id".into()),
            ))
        });
        assert_eq!(metadata["openai"]["account_id"], "selected-account");
        assert_eq!(metadata["openai"]["id_token"], "selected-id");
    }
    #[tokio::test]
    async fn expired_failure_never_returns_stale_grant() {
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            "tenant:openai:1.signature".into(),
            "openai".into(),
            "tenant".into(),
        );
        let error = lifecycle
            .grant_with("openai", || async { anyhow::bail!("private token canary") })
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("canary"));
        assert!(
            lifecycle
                .grant_with("openai", || async { panic!("must back off") })
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn fresh_grant_never_requires_local_login_or_network() {
        let token = exchange("tenant").grant;
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            token.clone(),
            "openai".into(),
            "tenant".into(),
        );
        assert_eq!(
            lifecycle
                .grant_with("openai", || async { panic!("must not renew") })
                .await
                .unwrap(),
            token
        );
    }

    #[tokio::test]
    async fn changed_provider_is_rejected_without_replacing_grant() {
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            "tenant:openai:1.signature".into(),
            "openai".into(),
            "tenant".into(),
        );
        assert!(
            lifecycle
                .grant_with("openai", || async {
                    let mut next = exchange("tenant");
                    next.provider = "anthropic".into();
                    Ok(next)
                })
                .await
                .is_err()
        );
        assert_eq!(
            lifecycle.current.lock().await["openai"].token,
            "tenant:openai:1.signature"
        );
    }
}
