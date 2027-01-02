use super::optional_env;
use jcode_serverless::TenantId;
use jcode_serverless::gateway::AccountCheckUnavailable;
use std::path::PathBuf;
use std::sync::Arc;

/// Verifies a user's Jcode account token against `https://api.jcode.sh/v1/me`
/// (or `JCODE_API_BASE` if configured) and returns their canonical `TenantId`.
/// Any valid Jcode account (including free tier) is accepted; inference uses
/// the user's own BYOK credentials imported into `jcode-auth-proxy`.
pub fn jcode_account_verifier() -> jcode_serverless::gateway::AccountVerifier {
    account_verifier_with_storage(None)
}

pub(super) fn account_verifier_with_storage(
    storage_root: Option<PathBuf>,
) -> jcode_serverless::gateway::AccountVerifier {
    let client = reqwest::Client::new();
    let api_base = optional_env(crate::subscription_catalog::JCODE_API_BASE_ENV)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crate::subscription_catalog::DEFAULT_JCODE_API_BASE.to_string());
    Arc::new(move |account_token| {
        let client = client.clone();
        let api_base = api_base.clone();
        let storage_root = storage_root.clone();
        Box::pin(async move {
            let me = crate::subscription_api::fetch_subscription_me_with(
                &client,
                &api_base,
                &account_token,
            )
            .await
            .map_err(|e| {
                if e.is_temporary()
                    || matches!(
                        e,
                        crate::subscription_api::AccountApiError::Http {
                            status: 408 | 429,
                            ..
                        }
                    )
                {
                    anyhow::Error::new(AccountCheckUnavailable)
                } else {
                    anyhow::anyhow!("Jcode account verification failed: {e}")
                }
            })?;
            let tenant = TenantId::remote(me.account_id)?;
            if let Some(root) = storage_root {
                let store = jcode_serverless::TenantStore::for_tenant(&root, tenant.clone())?;
                let limit = me.serverless.map(|allowance| allowance.limit_seconds);
                tokio::task::spawn_blocking(move || {
                    jcode_serverless::gateway::set_verified_account(
                        &store,
                        limit,
                        &me.tier,
                        me.status.eq_ignore_ascii_case("active"),
                        me.account_created_at_unix_s,
                    )
                })
                .await??;
            }
            Ok(tenant)
        })
    })
}
