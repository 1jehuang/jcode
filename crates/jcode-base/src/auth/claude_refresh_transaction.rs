use super::*;
use anyhow::Context;

pub(super) async fn refresh_claude_pin_tokens_with(
    refresh_token: &str,
    pin: &jcode_provider_core::AccountPin,
    request: impl std::future::Future<Output = Result<OAuthTokens>>,
) -> Result<OAuthTokens> {
    let source = crate::auth::claude_cli_completion::validation_source()?;
    if let Some(source) = &source {
        source.reload()?;
        if source.saved_pin().is_some() {
            source.bind_saved(pin)?;
        }
    }
    let (label, expected) = claude_auth::capture_refresh_pin(pin, refresh_token)?;
    let tokens = request.await?;
    if let Some(source) = source {
        source.reload()?;
    }
    claude_auth::commit_captured_refresh(&label, Some(&expected), refresh_token, &tokens)?;
    Ok(tokens)
}

pub(super) async fn refresh_claude_tokens_with(
    refresh_token: &str,
    label: &str,
    request: impl std::future::Future<Output = Result<OAuthTokens>>,
) -> Result<OAuthTokens> {
    let source = crate::auth::claude_cli_completion::validation_source()?;
    if let Some(source) = &source {
        source.preflight_binding()?;
    }
    let original = source.as_ref().map(|source| source.reload()).transpose()?;
    let expected = claude_auth::capture_refresh_account(label, refresh_token)?;
    let tokens = request.await?;
    if let Some(source) = &source {
        source.reload()?;
        if expected.is_none()
            && source.commit_registered_admission(
                label,
                original
                    .as_ref()
                    .context("Claude validation source snapshot is unavailable")?,
                &tokens,
            )?
        {
            return Ok(tokens);
        }
    }
    claude_auth::commit_captured_refresh(label, expected.as_ref(), refresh_token, &tokens)?;
    Ok(tokens)
}

pub async fn refresh_selected_with<F, Fut>(refresh_token: &str, request: F) -> Result<OAuthTokens>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<OAuthTokens>>,
{
    if crate::auth::claude_cli_completion::validation_credentials()?.is_some() {
        return refresh_claude_tokens_for_account_with(refresh_token, "", request).await;
    }
    let (selected, source) = claude_auth::load_credentials_with_source()?;
    anyhow::ensure!(
        !refresh_token.is_empty() && selected.refresh_token == refresh_token,
        "Claude login changed before token refresh; retry with the current login"
    );
    match source {
        claude_auth::ClaudeRefreshSource::External(source) => {
            refresh_external_with(refresh_token, &source, request).await
        }
        claude_auth::ClaudeRefreshSource::Account(pin) => {
            source_refresh::refresh_claude_pin_with(
                Some(pin.clone()),
                pin.label,
                refresh_token.to_owned(),
                request,
            )
            .await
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
    let mut request = Some(request);
    let mut source = source.clone();
    loop {
        let (before, admitted) = source.admit()?;
        source = admitted;
        let key = source.flight_key(&before.refresh_token)?;
        let pending_request = &mut request;
        let source = source.clone();
        let result = crate::auth::refresh_coordinator::single_flight(
            key.clone(),
            || None,
            |_| false,
            |_| async move {
                // Consent/source validation is fallible and must run after taking the flight lock.
                let (current, source) = source.admit()?;
                if source.flight_key(&current.refresh_token)? != key {
                    return Ok(None);
                }
                if let Some(pin) = source.saved_pin() {
                    let request = pending_request
                        .take()
                        .context("Claude refresh request was already consumed")?;
                    let tokens = source_refresh::refresh_claude_record_with(
                        Some(pin.clone()),
                        pin.label.clone(),
                        refresh_token.to_owned(),
                        |refresh| async {
                            let current = source.reload()?;
                            let tokens = request(refresh).await.map_err(|error| {
                                let mut message = format!("{error:#}");
                                for secret in [&current.access_token, &current.refresh_token] {
                                    if !secret.is_empty() {
                                        message = message.replace(secret.as_str(), "[redacted]");
                                    }
                                }
                                anyhow::anyhow!(message)
                            })?;
                            source.reload()?;
                            Ok(tokens)
                        },
                    )
                    .await?;
                    source.reload()?;
                    return Ok(Some(tokens));
                }
                anyhow::ensure!(
                    !current.refresh_token.is_empty(),
                    "No refresh token available for approved Claude source"
                );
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
                    let request = pending_request
                        .take()
                        .context("Claude refresh request was already consumed")?;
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
                result.map(Some)
            },
        )
        .await?;
        if let Some(tokens) = result {
            return Ok(tokens);
        }
    }
}

pub(super) async fn refresh_claude_tokens_for_account_with<F, Fut>(
    refresh_token: &str,
    label: &str,
    request: F,
) -> Result<OAuthTokens>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<OAuthTokens>>,
{
    let label = crate::auth::claude_cli_completion::validation_refresh_label()?
        .unwrap_or_else(|| label.to_owned());
    source_refresh::refresh_claude_account_with(refresh_token.to_owned(), label, request).await
}

#[cfg(test)]
#[path = "claude_refresh_transaction_tests.rs"]
mod tests;
