use super::{claude, codex};
use anyhow::{Context, Result};
use jcode_provider_core::AccountPin;

pub fn claude_identity(account: &claude::AnthropicAccount) -> Option<String> {
    super::account_store::account_identity(account.email.as_deref(), None, &account.refresh)
}

pub fn openai_identity(account: &codex::OpenAiAccount) -> Option<String> {
    let account_id = account.account_id.clone().or_else(|| {
        account
            .id_token
            .as_deref()
            .and_then(codex::extract_account_id)
    });
    let email = account
        .email
        .clone()
        .or_else(|| account.id_token.as_deref().and_then(codex::extract_email));
    super::account_store::account_identity(None, account_id.as_deref(), "").or_else(|| {
        super::account_store::account_identity(email.as_deref(), None, &account.refresh_token)
    })
}

pub fn claude_pin(label: &str) -> Result<AccountPin> {
    let accounts = claude::list_accounts()?;
    let account = accounts
        .iter()
        .find(|account| account.label == label)
        .context("Saved Claude account is unavailable")?;
    Ok(AccountPin {
        label: label.into(),
        identity: claude_identity(account),
        record_id: account.record_id.clone(),
    })
}

pub fn openai_pin(label: &str) -> Result<AccountPin> {
    let accounts = codex::list_accounts()?;
    let account = accounts
        .iter()
        .find(|account| account.label == label)
        .context("Saved OpenAI account is unavailable")?;
    Ok(AccountPin {
        label: label.into(),
        identity: openai_identity(account),
        record_id: account.record_id.clone(),
    })
}

pub fn resolve_claude(pin: &AccountPin) -> Result<String> {
    let accounts = claude::list_accounts()?;
    if let Some(record_id) = &pin.record_id
        && !accounts
            .iter()
            .any(|account| account.record_id.as_ref() == Some(record_id))
    {
        anyhow::bail!("Pinned Claude record was removed; select the account again");
    }
    super::account_store::resolve_pin(
        pin,
        &accounts,
        |account| &account.label,
        claude_identity,
        |account| account.record_id.as_deref(),
    )
    .context("Pinned Claude identity is missing or ambiguous; select the account again")
}

pub fn resolve_openai(pin: &AccountPin) -> Result<String> {
    let accounts = codex::list_accounts()?;
    if let Some(record_id) = &pin.record_id
        && !accounts
            .iter()
            .any(|account| account.record_id.as_ref() == Some(record_id))
    {
        anyhow::bail!("Pinned OpenAI record was removed; select the workspace again");
    }
    // Legacy email pins must identify exactly one workspace, even at the old label.
    if pin.record_id.is_none()
        && let Some(email) = pin.identity.as_deref().filter(|identity| {
            identity.contains('@') && !identity.starts_with("id:") && !identity.starts_with("rt:")
        })
    {
        let mut matches = accounts.iter().filter(|account| {
            account
                .email
                .clone()
                .or_else(|| account.id_token.as_deref().and_then(codex::extract_email))
                .is_some_and(|value| value.trim().eq_ignore_ascii_case(email))
        });
        let account = matches
            .next()
            .context("Pinned OpenAI email is unavailable")?;
        anyhow::ensure!(
            matches.next().is_none(),
            "Pinned OpenAI email is ambiguous; select the workspace again"
        );
        return Ok(account.label.clone());
    }
    super::account_store::resolve_pin(
        pin,
        &accounts,
        |account| &account.label,
        openai_identity,
        |account| account.record_id.as_deref(),
    )
    .context("Pinned OpenAI identity is missing or ambiguous; select the workspace again")
}

pub fn normalize_claude_pin(pin: &AccountPin) -> Result<AccountPin> {
    let _lock = super::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    claude_pin(&resolve_claude(pin)?)
}

pub fn normalize_openai_pin(pin: &AccountPin) -> Result<AccountPin> {
    let _lock =
        super::account_store::lock_store(&crate::storage::jcode_dir()?, "openai-auth.json")?;
    openai_pin(&resolve_openai(pin)?)
}

/// Compare the selected saved records under one store lock, following display-label changes.
pub fn same_saved_account(
    kind: jcode_provider_core::AccountProviderKind,
    previous: &AccountPin,
    current: &AccountPin,
) -> Result<bool> {
    let (store, normalize): (&str, fn(&AccountPin) -> Result<AccountPin>) = match kind {
        jcode_provider_core::AccountProviderKind::Claude => ("auth.json", normalize_claude_pin),
        jcode_provider_core::AccountProviderKind::OpenAi => {
            ("openai-auth.json", normalize_openai_pin)
        }
    };
    let _lock = super::account_store::lock_store(&crate::storage::jcode_dir()?, store)?;
    Ok(normalize(previous)? == normalize(current)?)
}

pub fn load_claude(pin: &AccountPin) -> Result<(claude::ClaudeCredentials, String)> {
    let _lock = super::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    let label = resolve_claude(pin)?;
    Ok((claude::load_credentials_for_account(&label)?, label))
}

pub fn load_openai(pin: &AccountPin) -> Result<(codex::CodexCredentials, String)> {
    let _lock =
        super::account_store::lock_store(&crate::storage::jcode_dir()?, "openai-auth.json")?;
    let label = resolve_openai(pin)?;
    Ok((codex::load_credentials_for_account(&label)?, label))
}

/// Export the account named by a strong pin while keeping resolution and export atomic.
pub fn export_cloud_pin(
    provider: super::transfer::TransferProvider,
    pin: &AccountPin,
) -> Result<super::transfer::CloudCredentialTransfer> {
    use super::transfer::{TransferProvider, export_cloud_account_at};
    let home = crate::storage::jcode_dir()?;
    let _lock = super::account_store::lock_store(&home, provider.store_name())?;
    let current = match provider {
        TransferProvider::Claude => claude_pin(&resolve_claude(pin)?)?,
        TransferProvider::OpenAi => openai_pin(&resolve_openai(pin)?)?,
    };
    anyhow::ensure!(
        pin.record_id.is_none() || pin.record_id == current.record_id,
        "Pinned cloud account was replaced; retry the handoff"
    );
    Ok(export_cloud_account_at(
        &home,
        provider,
        Some(&current.label),
    )?)
}

/// Rebind a foreign pin only to the credential proven by the private handoff.
pub fn rebind_cloud_pin(
    provider: super::transfer::TransferProvider,
    label: &str,
    expected_fingerprint: &str,
) -> Result<AccountPin> {
    use super::transfer::{TransferProvider, export_cloud_account_at};
    use sha2::{Digest, Sha256};
    let home = crate::storage::jcode_dir()?;
    let _lock = super::account_store::lock_store(&home, provider.store_name())?;
    let payload = export_cloud_account_at(&home, provider, Some(label))?;
    anyhow::ensure!(
        format!("{:x}", Sha256::digest(payload.as_bytes())) == expected_fingerprint,
        "Transferred OAuth credential changed; retry the handoff before starting the session"
    );
    match provider {
        TransferProvider::Claude => claude_pin(label),
        TransferProvider::OpenAi => openai_pin(label),
    }
}

/// A legacy process-local selection must not fall through after another process renames it.
pub fn load_default_claude() -> Result<claude::ClaudeCredentials> {
    load_default_claude_with_source().map(|(credentials, _)| credentials)
}

pub fn load_default_claude_with_source()
-> Result<(claude::ClaudeCredentials, claude::ClaudeRefreshSource)> {
    let selected = claude::get_active_account_override();
    let _lock = selected
        .as_ref()
        .map(|_| super::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json"))
        .transpose()?;
    if let Some(label) = selected {
        claude_pin(&label)?;
    }
    claude::load_credentials_with_source()
}

pub fn load_default_openai(
    mode: jcode_provider_core::CredentialMode,
) -> Result<codex::CodexCredentials> {
    use jcode_provider_core::CredentialMode;
    if mode == CredentialMode::ApiKey {
        return codex::load_api_key_credentials();
    }
    let selected = codex::get_active_account_override();
    let _lock = selected
        .as_ref()
        .map(|_| {
            super::account_store::lock_store(&crate::storage::jcode_dir()?, "openai-auth.json")
        })
        .transpose()?;
    if let Some(label) = &selected {
        openai_pin(label)?;
    }
    if mode == CredentialMode::Auto && selected.is_none() {
        codex::load_credentials()
    } else {
        codex::load_oauth_credentials()
    }
}

/// Capture the exact renamed row while holding the existing store transaction lock.
pub fn rename_saved_account(
    provider: &str,
    old_label: &str,
    new_label: &str,
) -> Result<AccountPin> {
    let store = match provider {
        "claude" => "auth.json",
        "openai" => "openai-auth.json",
        _ => anyhow::bail!("Provider does not support saved account rename"),
    };
    super::account_store::validate_renamed_account_label(provider, old_label, new_label.trim())?;
    let _lock = super::account_store::lock_store(&crate::storage::jcode_dir()?, store)?;
    let mut pin = match provider {
        "claude" => {
            let pin = claude_pin(old_label)?;
            claude::rename_account(old_label, new_label)?;
            pin
        }
        _ => {
            let pin = openai_pin(old_label)?;
            codex::rename_account(old_label, new_label)?;
            pin
        }
    };
    pin.label = new_label.trim().to_owned();
    super::AuthStatus::invalidate_cache();
    Ok(pin)
}

#[cfg(test)]
#[path = "account_pin_identity_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "account_rename_tests.rs"]
mod rename_tests;

#[cfg(test)]
#[path = "account_default_tests.rs"]
pub(crate) mod default_tests;

/// Changing a stored default never changes a window's process-local selection.
pub fn set_default_saved_account(
    kind: jcode_provider_core::AccountProviderKind,
    label: &str,
) -> Result<()> {
    match kind {
        jcode_provider_core::AccountProviderKind::Claude => claude::set_default_account(label)?,
        jcode_provider_core::AccountProviderKind::OpenAi => codex::set_default_account(label)?,
    }
    if let Some(route) = super::account_pool::default_route_for_key(kind.key())
        && crate::config::Config::load()
            .provider
            .default_provider
            .as_deref()
            .is_some_and(|current| super::account_pool::same_route(current, route))
        && let Err(error) = super::account_pool::sync_order_with_default_route(route)
    {
        crate::logging::warn(&format!("Could not sync default account order: {error:#}"));
    }
    super::AuthStatus::invalidate_cache();
    crate::bus::Bus::global().publish_models_updated();
    Ok(())
}
