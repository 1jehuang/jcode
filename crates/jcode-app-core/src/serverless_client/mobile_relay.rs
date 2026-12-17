//! The phone's relay is not a source of truth for the tenant's provider accounts.
//! Importing a workspace's (often much older) snapshot can revoke the laptop's
//! logins, or conflict with an active hosted turn before the API even says hello.
use super::*;

pub(super) const READ_ONLY: &str = "JCODE_SERVERLESS_VAULT_READ_ONLY";

pub(super) fn read_only() -> bool {
    jcode_env::var(READ_ONLY).is_ok_and(|value| value == "1")
}

pub async fn bootstrap_mobile_relay(url: &str, requested: &str) -> Result<GrantExchange> {
    let token = crate::subscription_catalog::configured_api_key()
        .context("Sign in to your Jcode account before connecting a mobile relay")?;
    let exchange = relay_grant(url, &token, requested).await?;
    // The flag follows the owned daemon. Never populate named vault keys from
    // numeric slot IDs, or attempt missing-route repair from this workspace.
    crate::env::set_var(READ_ONLY, "1");
    install_grant(url, &exchange, &[]);
    Ok(exchange)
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
    let slots = optional_serverless_env(SERVERLESS_STORED_PROVIDERS_ENV).unwrap_or_default();
    let mut routes = Vec::new();
    for (provider, key, display) in [
        ("anthropic", "claude", "Claude"),
        ("openai", "openai", "OpenAI"),
    ] {
        if !slots.split(',').any(|slot| slot == provider) {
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
                account_verifier: Some(Arc::new(|token| {
                    Box::pin(async move {
                        anyhow::ensure!(token == "account", "invalid token");
                        TenantId::remote("mobile-user")
                    })
                })),
                turn_admission: None,
                turn_executor: None,
                worker_attach: None,
                reload_handler: None,
                admin_token: None,
                max_turns_per_minute: None,
            },
        )
        .await?;
        let url = format!("http://{}", gateway.addr());
        assert!(relay_grant(&url, "account", "auto").await.is_err());
        vault.insert(&tenant, "openai", SecretString::new("fixture"));
        let before = vault.routing_snapshot(tenant.as_key());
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
        Ok(())
    }
}
