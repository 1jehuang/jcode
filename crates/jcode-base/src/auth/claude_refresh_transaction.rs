use super::*;

pub(super) async fn refresh_claude_tokens_with(
    refresh_token: &str,
    label: &str,
    request: impl std::future::Future<Output = Result<OAuthTokens>>,
) -> Result<OAuthTokens> {
    let expected = claude_auth::capture_refresh_account(label, refresh_token)?;
    let tokens = request.await?;
    claude_auth::commit_captured_refresh(label, expected.as_ref(), refresh_token, &tokens)?;
    Ok(tokens)
}

pub(super) async fn refresh_selected_with<F, Fut>(
    refresh_token: &str,
    request: F,
) -> Result<OAuthTokens>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<OAuthTokens>>,
{
    let (selected, source) = claude_auth::load_credentials_with_source()?;
    anyhow::ensure!(
        !refresh_token.is_empty() && selected.refresh_token == refresh_token,
        "Claude login changed before token refresh; retry with the current login"
    );
    match source {
        claude_auth::ClaudeRefreshSource::External(source) => {
            refresh_external_with(refresh_token, &source, request).await
        }
        claude_auth::ClaudeRefreshSource::Account(label) => {
            refresh_account_with(refresh_token, &label, request).await
        }
    }
}

pub(super) async fn refresh_external_with<F, Fut>(
    refresh_token: &str,
    source: &claude_auth::ExternalClaudeRefreshSource,
    request: F,
) -> Result<OAuthTokens>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<OAuthTokens>>,
{
    crate::auth::refresh_coordinator::single_flight(
        source.flight_key(),
        || None,
        |_| false,
        |_| async move {
            // Consent/source validation is fallible and must run after taking the flight lock.
            let current = source.reload()?;
            anyhow::ensure!(
                current.refresh_token == refresh_token || !source.is_original_generation(&current),
                "Claude external rotation changed; retry with the current login"
            );
            if current.refresh_token != refresh_token
                && crate::auth::refresh_coordinator::expiry_is_fresh(current.expires_at)
            {
                return Ok(OAuthTokens {
                    access_token: current.access_token,
                    refresh_token: current.refresh_token,
                    expires_at: current.expires_at,
                    id_token: None,
                    scopes: current.scopes,
                });
            }
            let result = async {
                crate::auth::refresh_state::ensure_refresh_allowed(
                    "claude",
                    &current.refresh_token,
                    "Run `/login claude` to sign in again.",
                )?;
                let tokens = request(current.refresh_token.clone())
                    .await
                    .map_err(|error| {
                        let mut message = format!("{error:#}");
                        for secret in [&current.access_token, &current.refresh_token] {
                            if !secret.is_empty() {
                                message = message.replace(secret.as_str(), "[redacted]");
                            }
                        }
                        anyhow::anyhow!(message)
                    })?;
                source.commit(&current, &tokens)?;
                Ok(tokens)
            }
            .await;
            crate::auth::refresh_state::record_refresh_outcome(
                "claude",
                &current.refresh_token,
                &result,
            );
            result
        },
    )
    .await
}

pub(super) async fn refresh_account_with<F, Fut>(
    refresh_token: &str,
    label: &str,
    request: F,
) -> Result<OAuthTokens>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<OAuthTokens>>,
{
    let observed_refresh = refresh_token.to_string();
    let label = label.to_string();
    let result = crate::auth::refresh_coordinator::single_flight(
        format!("claude:{label}"),
        {
            let label = label.clone();
            move || stored_claude_tokens(&label)
        },
        {
            let observed = observed_refresh.clone();
            move |stored: &OAuthTokens| {
                stored.refresh_token != observed
                    && crate::auth::refresh_coordinator::expiry_is_fresh(stored.expires_at)
            }
        },
        move |stored: Option<OAuthTokens>| async move {
            // Prefer the newest stored refresh token over the caller's
            // possibly stale observation.
            let token = stored
                .map(|tokens| tokens.refresh_token)
                .filter(|token| !token.is_empty())
                .unwrap_or(observed_refresh);
            // Check the newest stored token under the flight lock, not the
            // caller's possibly superseded token. Usage polling used to bypass
            // the terminal-rejection guard and retry invalid_grant forever.
            crate::auth::refresh_state::ensure_refresh_allowed(
                "claude",
                &token,
                "Run `/login claude` to sign in again.",
            )?;
            refresh_claude_tokens_with(&token, &label, request(token.clone())).await
        },
    )
    .await;

    // Shared recorder: permanent rejections become terminal, transient
    // failures stay retryable. Same policy for every provider.
    crate::auth::refresh_state::record_refresh_outcome("claude", refresh_token, &result);

    result
}

#[cfg(test)]
#[path = "claude_refresh_transaction_tests.rs"]
mod tests;
