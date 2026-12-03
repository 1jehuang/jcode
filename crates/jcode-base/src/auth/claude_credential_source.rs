use super::*;

/// Load credentials for the active Anthropic account.
/// Falls through Claude Code -> jcode accounts -> OpenCode, preferring non-expired tokens.
pub fn load_credentials() -> Result<ClaudeCredentials> {
    load_credentials_with_source().map(|(credentials, _)| credentials)
}

/// Capture the approved source together with the credential it supplied.
pub fn load_credentials_with_source() -> Result<(ClaudeCredentials, ClaudeRefreshSource)> {
    let (credentials, source) = load_credentials_with_source_candidate(None, true)?;
    Ok((
        credentials,
        source.context("Credential source is unavailable")?,
    ))
}

/// A legacy runtime override must not fall through after its saved record is renamed.
pub fn load_legacy_credentials_with_source() -> Result<(ClaudeCredentials, ClaudeRefreshSource)> {
    let selected = get_active_account_override();
    let _lock = selected
        .as_ref()
        .map(|_| crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json"))
        .transpose()?;
    if let Some(label) = selected {
        crate::auth::account_pins::claude_pin(&label)?;
    }
    load_credentials_with_source()
}

/// Resolve the shared default with its exact approved refresh source.
pub fn load_default_credentials_with_source() -> Result<(ClaudeCredentials, ClaudeRefreshSource)> {
    let (credentials, source) = load_credentials_with_source_candidate(None, false)?;
    Ok((
        credentials,
        source.context("Credential source is unavailable")?,
    ))
}

pub(super) fn load_credentials_with_candidate(
    staged_native: Option<&ClaudeCredentials>,
    use_runtime_override: bool,
) -> Result<ClaudeCredentials> {
    load_credentials_with_source_candidate(staged_native, use_runtime_override)
        .map(|(credentials, _)| credentials)
}

/// Validate source precedence without importing or trusting a native snapshot.
pub fn load_credentials_with_staged_native(
    credentials: &ClaudeCredentials,
) -> Result<ClaudeCredentials> {
    load_credentials_with_candidate(Some(credentials), true)
}

fn load_credentials_with_source_candidate(
    staged_native: Option<&ClaudeCredentials>,
    use_runtime_override: bool,
) -> Result<(ClaudeCredentials, Option<ClaudeRefreshSource>)> {
    let with_source = |(credentials, source)| (credentials, Some(source));
    let now_ms = chrono::Utc::now().timestamp_millis();

    let mut expired_candidates: Vec<(&str, (ClaudeCredentials, Option<ClaudeRefreshSource>))> =
        Vec::new();

    let claude_code_allowed = match claude_code_path() {
        Ok(path) => crate::config::Config::external_auth_source_allowed_for_path_cached(
            CLAUDE_CODE_AUTH_SOURCE_ID,
            &path,
        ),
        Err(error) => {
            crate::logging::debug(&format!(
                "Cannot resolve Claude Code credential path: {error}"
            ));
            false
        }
    };
    if claude_code_allowed && let Ok(creds) = load_claude_code_credentials() {
        let resolved = external_refresh::resolve(
            external_refresh::Source::Claude(ExternalClaudeAuthSource::ClaudeCode),
            creds,
        )
        .map(with_source)?;
        if resolved.0.expires_at > now_ms {
            return Ok(resolved);
        }
        expired_candidates.push(("claude", resolved));
    }

    // Claude Code's `CLAUDE_CODE_OAUTH_TOKEN` env var. Reading the env var is
    // cheap and never prompts, so it is consulted live on the hot path (after
    // the user has approved importing Claude Code native credentials). The
    // macOS Keychain is NOT read here: it can trigger an interactive unlock
    // prompt, so it is read once at import time and copied into jcode's own
    // auth.json (see `import_native_credentials_into_account`).
    if (staged_native.is_some() || native_source_allowed())
        && let Some(creds) = load_claude_code_env_credentials()
    {
        let resolved = if staged_native.is_some() {
            (creds, None)
        } else {
            with_source(external_refresh::resolve(
                external_refresh::Source::Native,
                creds,
            )?)
        };
        if resolved.0.expires_at > now_ms {
            return Ok(resolved);
        }
        expired_candidates.push(("claude-native", resolved));
    }

    let jcode_credentials = match staged_native {
        Some(credentials) => Ok((credentials.clone(), None)),
        None => load_jcode_credentials(use_runtime_override).map(with_source),
    };
    if let Ok(resolved) = jcode_credentials {
        if resolved.0.expires_at > now_ms {
            return Ok(resolved);
        }
        expired_candidates.push(("jcode", resolved));
    }

    let opencode_allowed = match opencode_path() {
        Ok(path) => {
            crate::config::Config::external_auth_source_allowed_for_path_cached(
                OPENCODE_AUTH_SOURCE_ID,
                &path,
            ) || crate::config::Config::external_auth_source_allowed_for_path_cached(
                crate::auth::external::OPENCODE_AUTH_JSON_SOURCE_ID,
                &path,
            )
        }
        Err(error) => {
            crate::logging::debug(&format!("Cannot resolve OpenCode credential path: {error}"));
            false
        }
    };
    if opencode_allowed && let Ok(creds) = load_opencode_credentials() {
        let resolved = external_refresh::resolve(
            external_refresh::Source::Claude(ExternalClaudeAuthSource::OpenCode),
            creds,
        )
        .map(with_source)?;
        if resolved.0.expires_at > now_ms {
            return Ok(resolved);
        }
        expired_candidates.push(("opencode", resolved));
    }

    if let Some(resolved) =
        crate::auth::external::load_anthropic_oauth_tokens_with_source(|tokens, source| {
            let creds = ClaudeCredentials {
                access_token: tokens.access_token,
                refresh_token: tokens.refresh_token,
                expires_at: tokens.expires_at,
                scopes: Vec::new(),
                subscription_type: Some("max".to_string()),
            };
            let resolved = with_source(external_refresh::resolve(
                external_refresh::Source::Other(source),
                creds,
            )?);
            let expires_at = resolved.0.expires_at;
            Ok((resolved, expires_at))
        })?
    {
        if resolved.0.expires_at > now_ms {
            return Ok(resolved);
        }
        expired_candidates.push(("external", resolved));
    }

    if let Some((_source, creds)) = expired_candidates.into_iter().next() {
        return Ok(creds);
    }

    anyhow::bail!("No Claude OAuth credentials found (checked Claude Code, jcode, external auth)")
}

/// Load credentials from the active jcode account (multi-account aware).
fn load_jcode_credentials(
    use_runtime_override: bool,
) -> Result<(ClaudeCredentials, ClaudeRefreshSource)> {
    let _lock = crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    let auth = load_auth_file()?;
    if auth.anthropic_accounts.is_empty() {
        anyhow::bail!("No anthropic accounts configured in jcode auth.json");
    }

    let active_label = use_runtime_override
        .then(get_active_account_override)
        .flatten()
        .or(auth.active_anthropic_account)
        .unwrap_or_else(primary_account_label);

    let account = auth
        .anthropic_accounts
        .iter()
        .find(|a| a.label == active_label)
        .or_else(|| auth.anthropic_accounts.first())
        .context("No anthropic accounts in jcode auth.json")?;

    Ok((
        ClaudeCredentials {
            access_token: account.access.clone(),
            refresh_token: account.refresh.clone(),
            expires_at: account.expires,
            scopes: account.scopes.clone(),
            subscription_type: account
                .subscription_type
                .clone()
                .or_else(|| Some("max".to_string())),
        },
        ClaudeRefreshSource::Account(jcode_provider_core::AccountPin {
            label: account.label.clone(),
            identity: crate::auth::account_pins::claude_identity(account),
            record_id: account.record_id.clone(),
        }),
    ))
}
