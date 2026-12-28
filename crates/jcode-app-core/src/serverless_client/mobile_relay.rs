//! The phone's relay is not a source of truth for the tenant's provider accounts.
//! Importing a workspace's (often much older) snapshot can revoke the laptop's
//! logins, or conflict with an active hosted turn before the API even says hello.
use super::*;

pub(super) const READ_ONLY: &str = "JCODE_SERVERLESS_VAULT_READ_ONLY";

pub(super) fn read_only() -> bool {
    jcode_env::var(READ_ONLY).is_ok_and(|value| value == "1")
}

pub async fn bootstrap_mobile_relay(url: &str, requested: &str) -> Result<GrantExchange> {
    let exchange = if jcode_env::var_os("JCODE_EXECUTION_ACCOUNT_SHA256").is_some() {
        // The isolated workspace does not receive a subscription key. Only
        // the authenticated SSH client can pass a short-lived tenant grant.
        let encoded = jcode_env::var("JCODE_MOBILE_GRANT_B64").context("Missing mobile grant")?;
        anyhow::ensure!(
            url == DEFAULT_SERVERLESS_URL,
            "Unexpected execution gateway"
        );
        let account = jcode_env::var("JCODE_EXECUTION_ACCOUNT_SHA256")?;
        let exchange =
            decode_grant(&encoded, &account, now_unix_s()).context("Invalid mobile grant")?;
        validate_grant(url, &exchange).await?;
        // Keep the grant until it validates so a network blip can retry.
        crate::env::remove_var("JCODE_MOBILE_GRANT_B64");
        crate::env::set_var("JCODE_MOBILE_EXECUTION", "1");
        exchange
    } else {
        let token = crate::subscription_catalog::configured_api_key()
            .context("Sign in to your Jcode account before connecting a mobile relay")?;
        relay_grant(url, &token, requested).await?
    };
    // The flag follows the owned daemon. Never populate named vault keys from
    // numeric slot IDs, or attempt missing-route repair from this workspace.
    crate::env::set_var(READ_ONLY, "1");
    install_grant(url, &exchange, &[]);
    Ok(exchange)
}

// The digest is pinned by the operator in the task definition. This is a
// scope check, NOT signature verification. Only the gateway knows the signer.
fn decode_grant(encoded: &str, account: &str, now: u64) -> Option<GrantExchange> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    if encoded.len() > 65520 {
        return None;
    }
    let Ok(bytes) = STANDARD.decode(encoded) else {
        return None;
    };
    let Ok(ex) = serde_json::from_slice::<GrantExchange>(&bytes) else {
        return None;
    };
    let (payload, signature) = ex.grant.rsplit_once('.')?;
    let mut parts = payload.split(':');
    let (tenant, provider) = (parts.next()?, parts.next()?);
    let Ok(expiry) = parts.next()?.parse::<u64>() else {
        return None;
    };
    if parts.next().is_some()
        || signature.len() != 64
        || !signature.bytes().all(|b| b.is_ascii_hexdigit())
        || tenant != ex.tenant_id
        || provider != ex.provider
        || !matches!(provider, "anthropic" | "openai")
        || jcode_serverless::TenantId::remote(tenant).is_err()
        || format!("{:x}", Sha256::digest(tenant.as_bytes())) != account
        || expiry <= now.saturating_add(60)
        || expiry > now.saturating_add(3660)
        || ex.imported_providers != 0
        || !has(&ex, provider)
        || ex.stored_providers.iter().any(|p| p.contains([',', '\0']))
    {
        return None;
    }
    Some(ex)
}

async fn validate_grant(url: &str, ex: &GrantExchange) -> Result<()> {
    conversation::require_context_support(url, None, false).await?;
    // A read-only progress lookup runs *after* grant verification. Never
    // accept a generic proxy 404 or create a session to test authentication.
    let nonce = uuid::Uuid::new_v4();
    let response = build_client(url, None)?
        .get(format!("{url}/v1/sessions/{nonce}/turns/{nonce}/progress"))
        .header(GRANT_HEADER, &ex.grant)
        .send()
        .await?;
    anyhow::ensure!(
        response.status() == reqwest::StatusCode::NOT_FOUND
            && response.bytes().await?.as_ref() == b"no active turn",
        "Execution grant not accepted"
    );
    Ok(())
}

pub(crate) fn execution() -> bool {
    jcode_env::var("JCODE_MOBILE_EXECUTION").is_ok_and(|value| value == "1")
}

/// Keep the task while work is underway, including after the phone suspends.
/// Dropping the turn cancels its timer. The supervisor still bounds task age.
pub(super) fn heartbeat() -> Option<tokio_util::task::AbortOnDropHandle<()>> {
    if !execution() {
        return None;
    }
    Some(tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
        async {
            loop {
                if let Err(e) = tokio::fs::write("/run/jcode/activity", b"1").await {
                    crate::logging::warn(&format!("Execution heartbeat failed: {}", e.kind()));
                }
                tokio::time::sleep(Duration::from_secs(20)).await;
            }
        },
    )))
}

async fn relay_grant(url: &str, token: &str, requested: &str) -> Result<GrantExchange> {
    let auto = matches!(requested, "" | "auto");
    let mut provider = match requested {
        "" | "auto" | "claude" | "anthropic" | "anthropic-api" => "anthropic",
        "openai" | "openai-api" => "openai",
        _ => anyhow::bail!("Mobile cloud requires a hosted inference provider"),
    };
    conversation::require_context_support(url, None, false).await?;
    // This is the same non-mutating exchange as renewal, not an empty routed
    // snapshot. The signed grant is provider-bound, so an OpenAI-only vault
    // needs its own grant instead of relabelling the first one.
    let mut ex = exchange_grant(url, token, provider, HashMap::new()).await?;
    if auto && !has(&ex, provider) && has(&ex, "openai") {
        provider = "openai";
        let next = exchange_grant(url, token, provider, HashMap::new()).await?;
        anyhow::ensure!(
            next.tenant_id == ex.tenant_id,
            "Cloud account changed during sign-in"
        );
        ex = next;
    }
    anyhow::ensure!(
        ex.provider == provider
            && !ex.tenant_id.is_empty()
            && !ex.grant.is_empty()
            && ex.imported_providers == 0,
        "Invalid mobile relay grant"
    );
    anyhow::ensure!(
        has(&ex, provider),
        "No matching hosted provider. Sync your logins from Jcode on your computer and reconnect."
    );
    Ok(ex)
}

fn has(exchange: &GrantExchange, provider: &str) -> bool {
    exchange
        .stored_providers
        .iter()
        .any(|slot| slot == provider)
}

/// A stored primary slot identifies a provider, not an OAuth label or an API
/// key. Only expose provider-default routes. Explicit saved pins are resolved
/// separately by exact_route and are never changed by catalog discovery.
pub(super) fn routes() -> Vec<crate::provider::ModelRoute> {
    let Some(slots) = optional_serverless_env(SERVERLESS_STORED_PROVIDERS_ENV) else {
        return Vec::new();
    };
    hosted_routes(|provider| slots.split(',').any(|slot| slot == provider))
}

/// The direct gateway already knows which primary slots the tenant has.
/// Do not consult the gateway process's own serverless login or named accounts.
pub(crate) fn mobile_models(slots: &[String]) -> Vec<jcode_harness_api::ModelRouteInfo> {
    hosted_routes(|provider| slots.iter().any(|slot| slot == provider))
        .into_iter()
        .map(|route| jcode_harness_api::ModelRouteInfo {
            model: route.model,
            provider: route.provider,
            api_method: route.api_method,
            available: route.available,
            detail: route.detail,
            usage: None,
        })
        .collect()
}

fn hosted_routes(has_slot: impl Fn(&str) -> bool) -> Vec<crate::provider::ModelRoute> {
    let mut routes = Vec::new();
    for (provider, key, display) in [
        ("anthropic", "claude", "Claude"),
        ("openai", "openai", "OpenAI"),
    ] {
        if !has_slot(provider) {
            continue;
        }
        for model in routing_catalog::models_for_key(key) {
            if crate::provider::is_listable_model_name(&model)
                && exact_route::compatible(provider, None, &model)
            {
                routes.push(crate::provider::ModelRoute {
                    model,
                    provider: display.to_string(),
                    api_method: format!("serverless:{provider}"),
                    detail: "Hosted default account".into(),
                    available: true,
                    cheapness: None,
                    usage: None,
                });
            }
        }
    }
    routes
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_serverless::{
        SecretString, TenantId,
        auth_proxy::{AuthProxyServer, TenantGrantSigner, TenantSecretVault},
        gateway::{GatewayHandlers, ServerlessGateway},
    };
    use std::sync::Arc;

    #[tokio::test]
    async fn mobile_relay_uses_the_hosted_vault_without_an_import_or_inference_fallback()
    -> Result<()> {
        let signer = TenantGrantSigner::new(SecretString::new("relay-test"));
        let tenant = TenantId::remote("mobile-user")?;
        let vault = TenantSecretVault::new();
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse()?,
            "127.0.0.1:1".parse()?,
            signer.clone(),
            vault.clone(),
        )
        .await?;
        let root = tempfile::tempdir()?;
        let gateway = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse()?,
            root.path().into(),
            format!("http://{}", proxy.addr()),
            signer.clone(),
            GatewayHandlers {
                mobile_models: None,
                mobile_oauth: None,
                account_verifier: Some(Arc::new(|token| {
                    Box::pin(async move {
                        anyhow::ensure!(token == "account", "invalid token");
                        TenantId::remote("mobile-user")
                    })
                })),
                turn_admission: None,
                turn_executor: None,
                worker_attach: None,
                mobile_device: None,
                reload_handler: None,
                admin_token: None,
                max_turns_per_minute: None,
            },
        )
        .await?;
        let url = format!("http://{}", gateway.addr());
        assert!(relay_grant(&url, "account", "auto").await.is_err());
        assert!(relay_grant(&url, "account", "jcode").await.is_err());
        let selected = |id: &str| {
            serde_json::from_value::<MobileCloudPlan>(serde_json::json!({
                "account_id":id, "model":"claude-haiku-5-5", "use_jcode_plan":true
            }))
            .unwrap()
        };
        let plan = selected("mobile-user");
        let grant = plan.grant(&url, "account").await?;
        assert_eq!(
            signer.verify(&grant.grant)?,
            ("mobile-user".into(), "worker".into())
        );
        assert!(grant.stored_providers.is_empty());
        assert!(selected("other-user").grant(&url, "account").await.is_err());
        assert!(plan.grant(&url, "other").await.is_err());
        assert!(plan.bootstrap(&url).await.is_err());
        vault.insert(&tenant, "openai", SecretString::new("fixture"));
        let before = vault.routing_snapshot(tenant.as_key());
        assert!(
            plan.grant(&url, "account")
                .await?
                .stored_providers
                .is_empty()
        );
        assert_eq!(vault.routing_snapshot(tenant.as_key()), before);
        for provider in ["auto", "openai"] {
            let grant = relay_grant(&url, "account", provider).await?;
            assert_eq!(grant.imported_providers, 0);
            assert_eq!(
                signer.verify(&grant.grant)?,
                ("mobile-user".into(), "openai".into())
            );
        }
        assert!(relay_grant(&url, "other", "auto").await.is_err());
        assert!(relay_grant(&url, "account", "claude").await.is_err());
        assert!(relay_grant(&url, "account", "worker").await.is_err());
        assert_eq!(vault.routing_snapshot(tenant.as_key()), before);
        vault.insert(&tenant, "anthropic", SecretString::new("fixture-two"));
        let grant = relay_grant(&url, "account", "auto").await?;
        assert_eq!(grant.provider, "anthropic");
        assert_eq!(grant.stored_providers, ["anthropic", "openai"]);
        use base64::{Engine, engine::general_purpose::STANDARD};
        use sha2::{Digest, Sha256};
        let account = format!("{:x}", Sha256::digest(tenant.as_key().as_bytes()));
        let encoded = STANDARD.encode(serde_json::to_vec(&grant)?);
        assert!(decode_grant("not/base64!", &account, now_unix_s()).is_none());
        assert!(decode_grant(&encoded, "wrong", now_unix_s()).is_none());
        assert!(decode_grant(&encoded, &account, now_unix_s() + 3600).is_none());
        let mut decoded = decode_grant(&encoded, &account, now_unix_s()).unwrap();
        validate_grant(&url, &decoded).await?;
        decoded.grant.push('0');
        assert!(validate_grant(&url, &decoded).await.is_err());
        Ok(())
    }
}
