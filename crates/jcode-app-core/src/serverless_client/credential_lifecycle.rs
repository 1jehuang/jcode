//! Local-client grant renewal. Clones share one lock per provider and never re-upload
//! stale credential snapshots or mutate process-global serverless state.
use super::*;
use std::sync::Arc;
use tokio::sync::Mutex;

#[path = "sandbox.rs"]
pub(super) mod sandbox;

/// Exchange a Jcode account token (+ optional BYOK credentials) for a signed
/// `X-Jcode-Tenant-Grant` from `POST /v1/auth/exchange`.
pub async fn exchange_grant(
    gateway_url: &str,
    account_token: &str,
    provider: &str,
    credentials: HashMap<String, String>,
) -> Result<GrantExchange> {
    exchange_grant_with_routing(gateway_url, account_token, provider, credentials, None).await
}

/// Exchange credentials together with a local routing policy snapshot.
pub async fn exchange_grant_with_routing(
    gateway_url: &str,
    account_token: &str,
    provider: &str,
    credentials: HashMap<String, String>,
    routing: Option<jcode_provider_core::VaultRoutingManifest>,
) -> Result<GrantExchange> {
    jcode_serverless::gateway::validate_byok_snapshot(&credentials)?;
    let client = build_http_client(gateway_url)?;
    let read_only = credentials.is_empty() && routing.is_none();
    if routing.is_some() {
        routing_capability::require_routing_capability(&client, gateway_url).await?;
    }
    let url = format!("{}/v1/auth/exchange", gateway_url.trim_end_matches('/'));
    let mut body = serde_json::json!({
        "account_token": account_token,
        "provider": provider,
        "credentials": credentials,
    });
    // Cosmetic operator metadata, never an authentication or routing input.
    if let Some(email) = crate::provider_catalog::load_env_value_from_env_or_config(
        crate::subscription_catalog::JCODE_ACCOUNT_EMAIL_ENV,
        crate::subscription_catalog::JCODE_ENV_FILE,
    )
    .filter(|email| !email.trim().is_empty())
    {
        body["account_email"] = serde_json::Value::String(email.trim().to_owned());
    }
    if let Some(routing) = routing {
        let oauth_credentials = collect_oauth_credentials(&credentials, &routing);
        if !oauth_credentials.is_empty() {
            body["oauth_credentials"] = serde_json::to_value(oauth_credentials)?;
        }
        body["routing"] = serde_json::to_value(routing)?;
    }
    let mut request = client.post(&url).json(&body);
    if read_only {
        // Don't spend the full vault upload deadline on one renewal probe.
        request = request.timeout(Duration::from_secs(15));
    }
    let resp = request
        .send()
        .await
        .with_context(|| format!("could not reach serverless gateway at {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        if read_only && crate::network_retry::transient_gateway_status(status.as_u16()) {
            // Preserve a typed status, not an untrusted proxy error page.
            resp.error_for_status_ref()
                .context("Serverless grant service unavailable")?;
        }
        let body = resp
            .text()
            .await
            .unwrap_or_else(|error| format!("<could not read error response: {error}>"));
        anyhow::bail!("auth exchange failed ({status}): {}", body.trim());
    }
    resp.json::<GrantExchange>()
        .await
        .context("invalid JSON from /v1/auth/exchange")
}

/// Upload this machine's current signed-in accounts as the tenant's vault
/// snapshot, the same exchange `jcode --serverless` performs at launch.
pub(super) async fn reupload_local_vault(
    gateway_url: &str,
    provider: &str,
    grant: &str,
    repair: Option<&jcode_serverless::gateway::TurnContext>,
    lifecycle: Option<&GrantLifecycle>,
) -> Result<()> {
    anyhow::ensure!(
        !mobile_relay::read_only()
            && !mobile_relay::execution()
            && matches!(provider, "openai" | "anthropic"),
        "Only a desktop relay can replace native hosted logins."
    );
    // Login, pre-dispatch recovery and in-flight repair all replace the
    // same tenant snapshot. Serialize collection as well as publication.
    let _guard = match lifecycle {
        Some(lifecycle) => Some(lifecycle.vault.upload.lock().await),
        None => None,
    };
    let account_token = crate::subscription_catalog::configured_api_key()
        .context("Local account sign-in required to re-upload credentials")?;
    // A login notification, like a repair, can follow a change of Jcode
    // account. Verify without importing and reuse this same account token.
    let (tenant, _) = grant.split_once(':').context("Invalid serverless grant")?;
    let check = exchange_grant(gateway_url, &account_token, provider, HashMap::new()).await?;
    anyhow::ensure!(
        check.provider == provider && !tenant.is_empty() && tenant == check.tenant_id,
        "Serverless account changed. Reconnect before syncing logins."
    );
    refresh_local_oauth_accounts().await;
    let (creds, vault_keys, api_slots) = collect_local_byok_upload();
    anyhow::ensure!(!creds.is_empty(), "{NO_LOCAL_PROVIDER_ACCOUNT}");
    let routing = routing_manifest::collect(&creds, &vault_keys, &api_slots);
    if let Some(context) = repair {
        let present = match context.route.as_ref() {
            Some(route) => {
                crate::serverless_runtime::snapshot_contains_route(provider, route, &routing)
            }
            None => creds.contains_key(provider),
        };
        anyhow::ensure!(
            present,
            "{MISSING_VAULT_ACCOUNT} Your message was received, but that login is unavailable locally. Use /login or choose another account with /model before sending again."
        );
    }
    exchange_grant_with_routing(gateway_url, &account_token, provider, creds, Some(routing))
        .await?;
    if let Some(lifecycle) = lifecycle {
        *lifecycle
            .vault
            .keys
            .write()
            .unwrap_or_else(|e| e.into_inner()) = vault_keys;
    }
    Ok(())
}

struct Vault {
    keys: std::sync::RwLock<Vec<String>>,
    upload: Mutex<()>,
}

type ProviderGrants = HashMap<String, Arc<Mutex<CurrentGrant>>>;

#[derive(Clone)]
pub(super) struct GrantLifecycle {
    gateway_url: String,
    tenant_id: String,
    grants: Arc<std::sync::Mutex<ProviderGrants>>,
    vault: Arc<Vault>,
    enrollment: Arc<Mutex<Option<sandbox::Enrollment>>>,
}

#[derive(Default)]
struct CurrentGrant {
    token: String,
    expires_at: u64,
    retry_after: u64,
    renewal_failed_offline: bool,
}

impl CurrentGrant {
    fn fallback(&self) -> Result<String> {
        if self.expires_at > now_unix_s() {
            return Ok(self.token.clone());
        }
        if self.renewal_failed_offline {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Serverless grant renewal unavailable: connection error",
            )
            .into());
        }
        anyhow::bail!("Serverless grant renewal unavailable")
    }
}

// Check the cache key, not the signature. Only the gateway can verify the latter.
pub(super) fn expiry(token: &str, tenant: &str, provider: &str) -> Option<u64> {
    let (payload, _) = token.rsplit_once('.')?;
    let (owner, rest) = payload.split_once(':')?;
    let (scope, timestamp) = rest.split_once(':')?;
    if owner != tenant || scope != provider {
        return None;
    }
    match timestamp.parse() {
        Ok(expires_at) => Some(expires_at),
        Err(_) => {
            crate::logging::debug("Invalid serverless grant expiry timestamp");
            None
        }
    }
}

impl GrantLifecycle {
    pub(super) fn new(
        gateway_url: String,
        initial_grant: String,
        provider: String,
        tenant_id: String,
    ) -> Self {
        let initial = CurrentGrant {
            expires_at: expiry(&initial_grant, &tenant_id, &provider).unwrap_or(0),
            token: initial_grant,
            ..Default::default()
        };
        Self {
            gateway_url,
            tenant_id,
            vault: Arc::new(Vault {
                keys: std::sync::RwLock::new(ServerlessGatewayProvider::vault_provider_keys()),
                upload: Default::default(),
            }),
            enrollment: Default::default(),
            grants: Arc::new(std::sync::Mutex::new(HashMap::from([(
                provider,
                Arc::new(Mutex::new(initial)),
            )]))),
        }
    }

    pub(super) fn vault_keys(&self) -> Vec<String> {
        self.vault
            .keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    // A model switch needs a read-only exchange, never another provider's
    // still-valid token. Drop the map lock before awaiting network I/O.
    fn current(&self, provider: &str) -> Arc<Mutex<CurrentGrant>> {
        self.grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(provider.to_owned())
            .or_default()
            .clone()
    }

    /// Stop must not wait for a proactive refresh or a busy cache lock while
    /// the submitted grant can still cancel the original turn.
    pub(super) async fn stop_grant(&self, provider: &str, submitted: String) -> Result<String> {
        let valid_until = expiry(&submitted, &self.tenant_id, provider)
            .context("Invalid original serverless grant")?;
        if valid_until > now_unix_s() {
            return Ok(submitted);
        }
        self.grant(provider).await
    }

    pub(super) async fn grant(&self, provider: &str) -> Result<String> {
        self.grant_with(provider, || async {
            anyhow::ensure!(
                !mobile_relay::execution(),
                "Reconnect to renew mobile access"
            );
            let account_token = crate::subscription_catalog::configured_api_key()
                .context("Local account sign-in required to renew serverless grant")?;
            // Empty credentials are intentional: renewal must not overwrite the
            // proxy's newer rotated OAuth credentials or selected routing policy.
            exchange_grant(&self.gateway_url, &account_token, provider, HashMap::new()).await
        })
        .await
    }

    async fn grant_with<F, Fut>(&self, provider: &str, renew: F) -> Result<String>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<GrantExchange>>,
    {
        let state = self.current(provider);
        let mut current = state.lock().await;
        let now = now_unix_s();
        // A draining gateway needs a full two-minute receipt window. Renew
        // before submission, never replace credentials in a pending POST.
        if current.expires_at > now.saturating_add(180) {
            return Ok(current.token.clone());
        }
        if current.retry_after > now {
            return current.fallback();
        }
        // Retry only connection failures, before any turn is submitted. A
        // network wake-up can outlast a single DNS lookup. Keep the lock so
        // concurrent callers share the recovery attempt.
        let mut result = renew().await;
        let mut changes = crate::network_retry::NetworkChanges::new();
        for delay in [1, 2, 4] {
            if current.expires_at > now_unix_s()
                || !matches!(&result, Err(e) if e.downcast_ref::<reqwest::Error>().is_some_and(|e| e.is_connect() && !e.is_timeout()))
            {
                break;
            }
            changes.wait(Duration::from_secs(delay)).await;
            result = renew().await;
        }
        let refreshed = match result {
            Ok(value) => value,
            Err(error) => {
                // Keep only the transport classification during cooldown. Exchange
                // context and HTTP error bodies can include URLs or credentials.
                current.renewal_failed_offline = error
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(preflight::transient_http);
                // Do not suppress the next turn retry (3s) after expiry.
                let now = now_unix_s();
                current.retry_after = if current.expires_at > now {
                    current.expires_at.min(now.saturating_add(10))
                } else {
                    now.saturating_add(2)
                };
                return current.fallback();
            }
        };
        // Never silently attach an existing session to a different local login.
        anyhow::ensure!(
            refreshed.tenant_id == self.tenant_id && refreshed.provider == provider,
            "Serverless grant renewal identity changed"
        );
        let expires_at = expiry(&refreshed.grant, &self.tenant_id, provider)
            .context("Malformed renewed serverless grant")?;
        anyhow::ensure!(
            expires_at > now_unix_s().saturating_add(60),
            "Renewed serverless grant expires too soon"
        );
        current.token = refreshed.grant;
        current.expires_at = expires_at;
        current.retry_after = 0;
        current.renewal_failed_offline = false;
        Ok(current.token.clone())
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
            grant: format!("{tenant}:openai:{}.signature", now_unix_s() + 3600),
            expires_in: 3600,
            imported_providers: 0,
            stored_providers: vec![],
        }
    }

    #[tokio::test]
    async fn stop_uses_a_live_submission_without_waiting_for_refresh() -> Result<()> {
        let current = exchange("tenant").grant;
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            current.clone(),
            "openai".into(),
            "tenant".into(),
        );
        let state = lifecycle.current("openai");
        let busy = state.lock().await;
        let live = format!("tenant:openai:{}.signature", now_unix_s() + 30);
        let stop = lifecycle.stop_grant("openai", live.clone());
        tokio::pin!(stop);
        assert!(
            matches!(futures::poll!(&mut stop), std::task::Poll::Ready(Ok(token)) if token == live)
        );
        drop(busy);
        assert_eq!(
            lifecycle
                .stop_grant("openai", "tenant:openai:1.signature".into())
                .await?,
            current
        );
        assert!(
            lifecycle
                .stop_grant("openai", "other:openai:1.signature".into())
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn provider_switch_requires_its_own_grant_for_the_original_tenant() -> Result<()> {
        let primary = exchange("tenant").grant;
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            primary.clone(),
            "openai".into(),
            "tenant".into(),
        );
        let fork = lifecycle.clone();
        let alternate = |tenant: &str| GrantExchange {
            provider: "anthropic".into(),
            grant: format!("{tenant}:anthropic:{}.signature", now_unix_s() + 3600),
            ..exchange(tenant)
        };
        assert!(
            fork.grant_with("anthropic", || async { Ok(alternate("other")) })
                .await
                .is_err()
        );
        let next = fork.grant_with("anthropic", || async {
            // Renewal must not lock out a different provider.
            assert_eq!(lifecycle.grant("openai").await?, primary);
            Ok(alternate("tenant"))
        });
        let next = tokio::time::timeout(Duration::from_secs(2), next).await??;
        assert!(next.starts_with("tenant:anthropic:"));
        assert_eq!(lifecycle.grant("anthropic").await?, next);
        assert_eq!(fork.grant("openai").await?, primary);
        Ok(())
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
            lifecycle.current("openai").lock().await.token,
            "tenant:openai:1.signature"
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
    fn expiry_requires_a_matching_tenant_and_provider() {
        let scoped = |token| expiry(token, "tenant", "openai");
        assert_eq!(scoped("tenant:openai:123.signature"), Some(123));
        assert_eq!(scoped("bad"), None);
        assert_eq!(scoped("tenant:openai:bad.signature"), None);
        assert_eq!(scoped("other:openai:123.signature"), None);
        assert_eq!(scoped("tenant:anthropic:123.signature"), None);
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
    async fn expired_grant_recovers_from_connect_failure() {
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            "tenant:openai:1.signature".into(),
            "openai".into(),
            "tenant".into(),
        );
        let attempts = AtomicUsize::new(0);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let token = lifecycle
            .grant_with("openai", || async {
                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    client
                        .get("http://127.0.0.1:0")
                        .send()
                        .await
                        .context("connect")?;
                }
                Ok(exchange("tenant"))
            })
            .await
            .unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(expiry(&token, "tenant", "openai").unwrap() > now_unix_s());
    }

    #[tokio::test]
    async fn expired_offline_failure_remains_recoverable_during_cooldown() {
        let lifecycle = GrantLifecycle::new(
            "unused".into(),
            "tenant:openai:1.signature".into(),
            "openai".into(),
            "tenant".into(),
        );
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = lifecycle
            .grant_with("openai", || async {
                client
                    .get("http://127.0.0.1:0/?token=canary")
                    .send()
                    .await
                    .context("private canary")?;
                unreachable!()
            })
            .await
            .unwrap_err();
        let cooldown = lifecycle
            .grant_with("openai", || async { panic!("must back off") })
            .await
            .unwrap_err();
        for err in [error, cooldown] {
            assert!(crate::network_retry::classify_network_interruption(err.as_ref()).is_some());
            assert_eq!(
                format!("{err:#}"),
                "Serverless grant renewal unavailable: connection error"
            );
        }
    }

    #[tokio::test]
    async fn renewal_forwards_transient_status_not_account_rejection_or_private_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (status, retryable) in [(503, true), (401, false), (403, false), (429, false)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let gateway = format!("http://{}", listener.local_addr().unwrap());
            let lifecycle = GrantLifecycle::new(
                gateway.clone(),
                "tenant:openai:1.signature".into(),
                "openai".into(),
                "tenant".into(),
            );
            let server = async {
                let (mut peer, _) = listener.accept().await.unwrap();
                let mut buf = [0; 4096];
                let size = peer.read(&mut buf).await.unwrap();
                assert!(buf[..size].starts_with(b"POST /v1/auth/exchange "));
                let body = "connection error: private canary";
                peer.write_all(format!("HTTP/1.1 {status} Rejected\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            };
            let renew = lifecycle.grant_with("openai", || {
                exchange_grant(&gateway, "fake-token", "openai", HashMap::new())
            });
            let ((), result) = tokio::join!(server, renew);
            let cooldown = lifecycle
                .grant_with("openai", || async {
                    panic!("should not exchange during cooldown")
                })
                .await;
            for err in [result.unwrap_err(), cooldown.unwrap_err()] {
                assert_eq!(
                    crate::network_retry::classify_network_interruption(err.as_ref()).is_some(),
                    retryable
                );
                assert_eq!(err.is::<io::Error>(), retryable);
                assert!(!format!("{err:#}").contains("canary"));
            }
        }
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
            .grant_with("openai", || async {
                anyhow::bail!("auth exchange failed (401): connection error canary")
            })
            .await
            .unwrap_err();
        let cooldown = lifecycle
            .grant_with("openai", || async { panic!("must back off") })
            .await
            .unwrap_err();
        for err in [error, cooldown] {
            assert!(crate::network_retry::classify_network_interruption(err.as_ref()).is_none());
            assert_eq!(format!("{err:#}"), "Serverless grant renewal unavailable");
        }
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
            lifecycle.current("openai").lock().await.token,
            "tenant:openai:1.signature"
        );
    }
}
