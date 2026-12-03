use super::*;

pub(super) async fn refresh_claude_tokens_with(
    refresh_token: &str,
    label: &str,
    request: impl std::future::Future<Output = Result<OAuthTokens>>,
) -> Result<OAuthTokens> {
    let expected = claude_auth::capture_refresh_account(label, refresh_token)?;
    let previous_scopes = if let Some(account) = &expected {
        account.scopes.clone()
    } else {
        match crate::auth::claude_cli_completion::validation_credentials()? {
            Some(credentials) => credentials.scopes,
            None => Vec::new(),
        }
    };
    let source = if expected.is_none() {
        crate::auth::claude_cli_completion::validation_credentials()?;
        crate::auth::claude_cli_completion::validation_source()
    } else {
        None
    };
    let tokens = if let Some(source) = &source {
        refresh_external_with(refresh_token, source, |_| request).await?
    } else {
        request.await?
    };
    let tokens = inherit_scopes(tokens, &previous_scopes);
    if let Some(source) = &source {
        claude_auth::commit_validation_external_refresh(label, refresh_token, &tokens, source)?;
    } else {
        claude_auth::commit_captured_refresh(label, expected.as_ref(), refresh_token, &tokens)?;
    }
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
    let validation_label = crate::auth::claude_cli_completion::validation_refresh_label()?;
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
            if let Some(label) = validation_label {
                refresh_claude_tokens_for_account_with(refresh_token, &label, request).await
            } else {
                refresh_saved_with(refresh_token, saved, None, request).await
            }
        }
        claude_auth::ClaudeRefreshSource::Account(label) => {
            refresh_claude_tokens_for_account_with(refresh_token, &label, request).await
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
    if let Some(expected) = crate::auth::claude_cli_completion::validation_credentials()? {
        let current = source.reload()?;
        anyhow::ensure!(
            current.access_token == expected.access_token
                && current.refresh_token == expected.refresh_token,
            "Claude validation login changed while waiting for refresh"
        );
    }
    let promoted = source.promoted()?;
    let source = promoted.as_ref().unwrap_or(source);
    if source.has_saved_grant() {
        let saved = source.bind_saved()?;
        let tokens = refresh_saved_with(refresh_token, saved, Some(source), request).await?;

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
                if let Some(expected) =
                    crate::auth::claude_cli_completion::validation_credentials()?
                {
                    anyhow::ensure!(
                        current.access_token == expected.access_token
                            && current.refresh_token == expected.refresh_token,
                        "Claude validation login changed while waiting for refresh"
                    );
                }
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
                    crate::auth::claude_cli_completion::follow_validation_refresh(
                        &current.refresh_token,
                        &tokens.access_token,
                        &tokens.refresh_token,
                        tokens.expires_at,
                    );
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

            return Ok(tokens);
        }
        if let Some(tokens) = tokens {
            return Ok(tokens);
        }
    }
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
            if let Some(expected) = crate::auth::claude_cli_completion::validation_credentials()? {
                let current = saved.reload()?;
                anyhow::ensure!(
                    current.access == expected.access_token
                        && current.refresh == expected.refresh_token,
                    "Claude validation login changed while waiting for refresh"
                );
            }
            let current = saved.preflight()?;
            if let Some(expected) = crate::auth::claude_cli_completion::validation_credentials()? {
                anyhow::ensure!(
                    current.access == expected.access_token
                        && current.refresh == expected.refresh_token,
                    "Claude validation login changed while waiting for refresh"
                );
            }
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

/// Stored Claude tokens for `label`, expressed as [`OAuthTokens`].
fn stored_claude_tokens(label: &str) -> Option<OAuthTokens> {
    let accounts = match claude_auth::list_accounts() {
        Ok(accounts) => accounts,
        Err(error) => {
            crate::logging::debug(&format!("Cannot reload stored Claude accounts: {error}"));
            return None;
        }
    };
    let account = accounts
        .into_iter()
        .find(|account| account.label == label)?;
    Some(OAuthTokens {
        access_token: account.access,
        refresh_token: account.refresh,
        expires_at: account.expires,
        id_token: None,
        scopes: account.scopes,
    })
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
    if !validating {
        let saved = claude_auth::prepare_saved_refresh(label)?;
        return refresh_saved_with(refresh_token, saved, None, request).await;
    }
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
            if stored_claude_tokens(&label).is_some() {
                let saved = claude_auth::prepare_saved_refresh(&label)?;
                refresh_saved_with(&token, saved, None, request).await
            } else {
                refresh_claude_tokens_with(&token, &label, request(token.clone())).await
            }
        },
    )
    .await;

    // Shared recorder: permanent rejections become terminal, transient
    // failures stay retryable. Same policy for every provider.
    crate::auth::refresh_state::record_refresh_outcome("claude", refresh_token, &result);

    result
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
