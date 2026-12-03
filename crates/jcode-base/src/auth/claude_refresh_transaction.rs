use super::*;

#[cfg(test)]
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
        claude_auth::ClaudeRefreshSource::Saved(saved) => {
            refresh_saved_with(refresh_token, saved, None, request).await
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
    let promoted = source.promoted()?;
    let source = promoted.as_ref().unwrap_or(source);
    if source.has_saved_grant() {
        let saved = source.bind_saved()?;
        let tokens = refresh_saved_with(refresh_token, saved, Some(source), request).await?;
        source.carry_verified_usage(&tokens.access_token);
        return Ok(tokens);
    }
    let mut request = Some(request);
    loop {
        let key = source.flight_key(&source.reload()?.refresh_token)?;
        let request_slot = &mut request;
        let mut promotion = None;
        let promotion_slot = &mut promotion;
        let tokens = crate::auth::refresh_coordinator::single_flight(
            key.clone(),
            || None,
            |_| false,
            |_| async move {
                if let Some(current) = source.promoted()? {
                    *promotion_slot = Some(current);
                    return Ok(None);
                }
                // Consent/source validation is fallible and must run after taking the flight lock.
                let current = source.reload()?;
                if source.flight_key(&current.refresh_token)? != key {
                    return Ok(None);
                }
                anyhow::ensure!(
                    current.refresh_token == refresh_token
                        || !source.is_original_generation(&current),
                    "Claude external rotation changed; retry with the current login"
                );
                if current.refresh_token != refresh_token
                    && crate::auth::refresh_coordinator::expiry_is_fresh(current.expires_at)
                {
                    return Ok(Some(OAuthTokens {
                        access_token: current.access_token,
                        refresh_token: current.refresh_token,
                        expires_at: current.expires_at,
                        id_token: None,
                        scopes: current.scopes,
                    }));
                }
                let result = async {
                    crate::auth::refresh_state::ensure_refresh_allowed(
                        "claude",
                        &current.refresh_token,
                        "Run `/login claude` to sign in again.",
                    )?;
                    let tokens = request_slot
                        .take()
                        .context("Claude refresh request already used")?(
                        current.refresh_token.clone(),
                    )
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
                    let tokens = inherit_scopes(tokens, &current.scopes);
                    source.commit(&current, &tokens)?;
                    Ok(tokens)
                }
                .await;
                crate::auth::refresh_state::record_refresh_outcome(
                    "claude",
                    &current.refresh_token,
                    &result,
                );
                result.map(Some)
            },
        )
        .await?;
        if let Some(current) = promotion {
            let saved = current.bind_saved()?;
            let request = request
                .take()
                .context("Claude refresh request already used")?;
            let tokens = refresh_saved_with(refresh_token, saved, Some(&current), request).await?;
            current.carry_verified_usage(&tokens.access_token);
            return Ok(tokens);
        }
        if let Some(tokens) = tokens {
            source.carry_verified_usage(&tokens.access_token);
            return Ok(tokens);
        }
    }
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
    let saved = claude_auth::prepare_saved_refresh(label)?;
    refresh_saved_with(refresh_token, saved, None, request).await
}

pub(super) async fn refresh_saved_with<F, Fut>(
    observed: &str,
    saved: claude_auth::SavedRefresh,
    source: Option<&claude_auth::ExternalClaudeRefreshSource>,
    request: F,
) -> Result<OAuthTokens>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<OAuthTokens>>,
{
    crate::auth::refresh_coordinator::single_flight(
        format!("claude-grant:{}", saved.flight),
        || None,
        |_| false,
        |_| async move {
            let current = saved.preflight()?;
            if let Some(source) = source {
                source.reload()?;
            }
            if current.refresh != observed
                && crate::auth::refresh_coordinator::expiry_is_fresh(current.expires)
            {
                return Ok(OAuthTokens {
                    access_token: current.access,
                    refresh_token: current.refresh,
                    expires_at: current.expires,
                    id_token: None,
                    scopes: current.scopes,
                });
            }
            let result = async {
                crate::auth::refresh_state::ensure_refresh_allowed(
                    "claude",
                    &current.refresh,
                    "Run `/login claude` to sign in again.",
                )?;
                let tokens = request(current.refresh.clone()).await.map_err(|error| {
                    let mut message = format!("{error:#}");
                    for secret in [&current.access, &current.refresh] {
                        if !secret.is_empty() {
                            message = message.replace(secret.as_str(), "[redacted]");
                        }
                    }
                    anyhow::anyhow!(message)
                })?;
                let tokens = inherit_scopes(tokens, &current.scopes);
                if let Some(source) = source {
                    source.reload()?;
                }
                saved.commit(&current, &tokens, source)?;
                Ok(tokens)
            }
            .await;
            crate::auth::refresh_state::record_refresh_outcome("claude", &current.refresh, &result);
            result
        },
    )
    .await
}

fn inherit_scopes(mut tokens: OAuthTokens, previous: &[String]) -> OAuthTokens {
    if tokens.scopes.is_empty() {
        tokens.scopes = previous.to_vec();
    }
    tokens
}

#[cfg(test)]
#[path = "claude_refresh_transaction_tests.rs"]
mod tests;
