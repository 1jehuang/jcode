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

pub(super) async fn refresh_claude_tokens_for_account_with<F>(
    refresh_token: &str,
    label: &str,
    request: impl FnOnce(String) -> F,
) -> Result<OAuthTokens>
where
    F: std::future::Future<Output = Result<OAuthTokens>>,
{
    let observed_refresh = refresh_token.to_string();
    let validation_label = crate::auth::claude_cli_completion::validation_refresh_label()?;
    let validating = validation_label.is_some();
    let label = validation_label.unwrap_or_else(|| label.to_string());
    let result = crate::auth::refresh_coordinator::single_flight(
        format!("claude:{label}"),
        {
            let label = label.clone();
            move || stored_claude_tokens(&label)
        },
        {
            let observed = observed_refresh.clone();
            move |stored: &OAuthTokens| {
                !validating
                    && stored.refresh_token != observed
                    && crate::auth::refresh_coordinator::expiry_is_fresh(stored.expires_at)
            }
        },
        move |stored: Option<OAuthTokens>| async move {
            let observed_refresh = if let Some(expected) =
                crate::auth::claude_cli_completion::validation_credentials()?
            {
                if let Some(stored) = &stored {
                    anyhow::ensure!(
                        stored.access_token == expected.access_token
                            && stored.refresh_token == expected.refresh_token,
                        "Claude validation login changed while waiting for refresh"
                    );
                    if stored.refresh_token != observed_refresh
                        && crate::auth::refresh_coordinator::expiry_is_fresh(stored.expires_at)
                    {
                        return Ok(stored.clone());
                    }
                }
                expected.refresh_token
            } else {
                observed_refresh
            };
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
