//! Follow the credential being served, independently of another window's default.
use super::*;

pub async fn refresh_claude_tokens_for_source(
    access_token: &str,
    refresh_token: &str,
) -> Result<OAuthTokens> {
    // Keep token-exchange futures off the foreground provider stack.
    run_refresh_transaction(Box::pin(refresh_claude_source_with(
        access_token.to_owned(),
        refresh_token.to_owned(),
        |refresh| async move { request_claude_token_refresh(&refresh).await },
    )))
    .await
}

async fn refresh_claude_source_with<F: std::future::Future<Output = Result<OAuthTokens>> + Send>(
    access: String,
    observed: String,
    request: impl FnOnce(String) -> F + Send,
) -> Result<OAuthTokens> {
    if crate::auth::claude_cli_completion::validation_credentials()?.is_some() {
        return claude_refresh_cas::refresh_claude_tokens_for_account_with(&observed, "", request)
            .await;
    }
    let (pin, label) = {
        let _lock =
            crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
        let account = claude_auth::list_accounts()?.into_iter().find(|account| {
            (!access.is_empty() && account.access == access)
                || (!observed.is_empty() && account.refresh == observed)
        });
        match account {
            Some(account) => (
                Some(crate::auth::account_pins::claude_pin(&account.label)?),
                account.label,
            ),
            None => (None, claude_auth::next_account_label()?),
        }
    };
    match pin {
        Some(pin) => refresh_claude_pin_with(Some(pin), label, observed, request).await,
        None => {
            let source =
                claude_auth::ExternalClaudeRefreshSource::capture_tokens(&access, &observed)?;
            claude_refresh_cas::refresh_external_with(&observed, &source, request).await
        }
    }
}

pub(super) async fn refresh_claude_account_with<
    F: std::future::Future<Output = Result<OAuthTokens>>,
>(
    observed: String,
    label: String,
    request: impl FnOnce(String) -> F,
) -> Result<OAuthTokens> {
    let pin = {
        let _lock =
            crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
        if claude_auth::list_accounts()?
            .iter()
            .any(|account| account.label == label)
        {
            Some(crate::auth::account_pins::claude_pin(&label)?)
        } else {
            None
        }
    };
    refresh_claude_pin_with(pin, label, observed, request).await
}

pub(super) async fn refresh_claude_pin_with<
    F: std::future::Future<Output = Result<OAuthTokens>>,
>(
    pin: Option<jcode_provider_core::AccountPin>,
    label: String,
    observed: String,
    request: impl FnOnce(String) -> F,
) -> Result<OAuthTokens> {
    let mut request = Some(request);
    loop {
        let before = match &pin {
            Some(pin) => {
                if crate::auth::claude_cli_completion::validation_credentials()?.is_none() {
                    claude_auth::prepare_saved_refresh(pin)?;
                }
                crate::auth::account_pins::load_claude(pin)?.0.refresh_token
            }
            None => crate::auth::claude_cli_completion::validation_credentials()?
                .map_or_else(|| observed.clone(), |tokens| tokens.refresh_token),
        };
        let key = claude_auth::grant_flight_key(&before)?;
        let pending = &mut request;
        let result = crate::auth::refresh_coordinator::single_flight(
            key.clone(),
            || None,
            |_| false,
            |_| async {
                let current = match &pin {
                    Some(pin) => crate::auth::account_pins::load_claude(pin)?.0.refresh_token,
                    None => crate::auth::claude_cli_completion::validation_credentials()?
                        .map_or_else(|| observed.clone(), |tokens| tokens.refresh_token),
                };
                if claude_auth::grant_flight_key(&current)? != key {
                    return Ok(None);
                }
                let request = pending.take().ok_or_else(|| {
                    anyhow::anyhow!("Claude refresh request was already consumed")
                })?;
                let source = crate::auth::claude_cli_completion::validation_source()?;
                if let Some(source) = &source {
                    source.reload()?;
                }
                let result = refresh_claude_record_with(
                    pin.clone(),
                    label.clone(),
                    observed.clone(),
                    request,
                )
                .await?;
                if let Some(source) = source {
                    source.reload()?;
                }
                Ok(Some(result))
            },
        )
        .await?;
        if let Some(tokens) = result {
            return Ok(tokens);
        }
    }
}

pub(super) async fn refresh_claude_record_with<
    F: std::future::Future<Output = Result<OAuthTokens>>,
>(
    pin: Option<jcode_provider_core::AccountPin>,
    label: String,
    observed: String,
    request: impl FnOnce(String) -> F,
) -> Result<OAuthTokens> {
    let validating = crate::auth::claude_cli_completion::validation_credentials()?.is_some();
    let key = match &pin {
        Some(pin) => crate::auth::refresh_coordinator::saved_account_key("claude", pin)?,
        None => format!("claude:{label}"),
    };
    let result = crate::auth::refresh_coordinator::single_flight(
        key,
        {
            let pin = pin.clone();
            let label = label.clone();
            move || {
                if pin.is_none() && validating {
                    return claude_auth::list_accounts()
                        .map(|accounts| {
                            accounts
                                .into_iter()
                                .find(|account| account.label == label)
                                .map(|account| OAuthTokens {
                                    access_token: account.access,
                                    refresh_token: account.refresh,
                                    expires_at: account.expires,
                                    id_token: None,
                                    scopes: account.scopes,
                                })
                        })
                        .transpose();
                }
                pin.map(|pin| {
                    if !validating {
                        claude_auth::prepare_saved_refresh(&pin)?;
                    }
                    crate::auth::account_pins::load_claude(&pin).map(|(creds, _)| OAuthTokens {
                        access_token: creds.access_token,
                        refresh_token: creds.refresh_token,
                        expires_at: creds.expires_at,
                        id_token: None,
                        scopes: creds.scopes,
                    })
                })
            }
        },
        |stored: &Result<OAuthTokens>| match stored {
            Ok(tokens) => {
                !validating
                    && tokens.refresh_token != observed
                    && crate::auth::refresh_coordinator::expiry_is_fresh(tokens.expires_at)
            }
            Err(_) => true,
        },
        |stored| async {
            let stored = stored.transpose()?;
            let observed = if let Some(expected) =
                crate::auth::claude_cli_completion::validation_credentials()?
            {
                if let Some(stored) = &stored {
                    anyhow::ensure!(
                        stored.access_token == expected.access_token
                            && stored.refresh_token == expected.refresh_token,
                        "Claude validation login changed while waiting for refresh"
                    );
                    if stored.refresh_token != observed
                        && crate::auth::refresh_coordinator::expiry_is_fresh(stored.expires_at)
                    {
                        return Ok(Ok(stored.clone()));
                    }
                }
                expected.refresh_token
            } else {
                observed.clone()
            };
            let refresh = stored
                .as_ref()
                .map_or(observed.as_str(), |tokens| tokens.refresh_token.as_str());
            crate::auth::refresh_state::ensure_refresh_allowed(
                "claude",
                refresh,
                "Run `/login claude` to sign in again.",
            )?;
            let request = request(refresh.to_owned());
            let result = match &pin {
                Some(pin) => {
                    claude_refresh_cas::refresh_claude_pin_tokens_with(refresh, pin, request).await
                }
                None => {
                    claude_refresh_cas::refresh_claude_tokens_with(refresh, &label, request).await
                }
            };
            // Cache hits and guard failures are not exchanges. Record only the
            // selected token, before the next waiter can acquire the lock.
            crate::auth::refresh_state::record_refresh_outcome("claude", refresh, &result);
            result.map(Ok)
        },
    )
    .await
    .and_then(|result| result);
    result
}

pub async fn refresh_openai_tokens_for_source(
    access_token: &str,
    refresh_token: &str,
) -> Result<OAuthTokens> {
    run_refresh_transaction(Box::pin(refresh_openai_source_at(
        access_token.to_owned(),
        refresh_token.to_owned(),
        openai::TOKEN_URL,
        OPENAI_REFRESH_TIMEOUT,
    )))
    .await
}

async fn refresh_openai_source_at(
    access: String,
    observed: String,
    token_url: &str,
    timeout: Duration,
) -> Result<OAuthTokens> {
    let pin = {
        let _lock = crate::auth::account_store::lock_store(
            &crate::storage::jcode_dir()?,
            "openai-auth.json",
        )?;
        crate::auth::codex::list_accounts()?
            .into_iter()
            .find(|account| {
                (!access.is_empty() && account.access_token == access)
                    || (!observed.is_empty() && account.refresh_token == observed)
            })
            .map(|account| crate::auth::account_pins::openai_pin(&account.label))
            .transpose()?
    };
    let Some(pin) = pin else {
        return refresh_openai_tokens_at(token_url, timeout, &observed, None).await;
    };
    refresh_openai_pin_at(pin, observed, token_url, timeout).await
}

pub(super) async fn refresh_openai_pin_at(
    pin: jcode_provider_core::AccountPin,
    observed: String,
    token_url: &str,
    timeout: Duration,
) -> Result<OAuthTokens> {
    crate::auth::refresh_coordinator::single_flight(
        crate::auth::refresh_coordinator::saved_account_key("openai", &pin)?,
        {
            let pin = pin.clone();
            move || {
                Some(
                    crate::auth::account_pins::load_openai(&pin).map(|(creds, _)| OAuthTokens {
                        access_token: creds.access_token,
                        refresh_token: creds.refresh_token,
                        expires_at: creds.expires_at.unwrap_or(0),
                        id_token: creds.id_token,
                        scopes: Vec::new(),
                    }),
                )
            }
        },
        |stored: &Result<OAuthTokens>| match stored {
            Ok(tokens) => {
                tokens.refresh_token != observed
                    && crate::auth::refresh_coordinator::expiry_is_fresh(tokens.expires_at)
            }
            Err(_) => true,
        },
        |stored| async {
            let stored = stored.transpose()?;
            let refresh = stored
                .as_ref()
                .map_or(observed.as_str(), |tokens| tokens.refresh_token.as_str());
            crate::auth::refresh_state::ensure_refresh_allowed(
                "openai",
                refresh,
                "Run /login openai or `jcode login --provider openai` to sign in again.",
            )?;
            openai_refresh_cas::refresh_openai_pin_with(
                refresh,
                &pin,
                request_openai_token_refresh(token_url, timeout, refresh),
            )
            .await
            .map(Ok)
        },
    )
    .await?
}

#[cfg(test)]
#[path = "oauth_source_refresh_tests.rs"]
mod tests;
