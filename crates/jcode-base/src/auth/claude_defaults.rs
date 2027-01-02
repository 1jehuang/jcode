//! Stored defaults do not change another window's legacy runtime selector.
use super::*;

pub fn default_account_label() -> Result<Option<String>> {
    let auth = load_auth_file()?;
    Ok(crate::auth::account_store::active_account_label(
        None,
        auth.active_anthropic_account,
        &auth.anthropic_accounts,
        |account| account.label.as_str(),
    ))
}

/// Change the stored default without changing this process's existing selection.
pub fn set_default_account(label: &str) -> Result<()> {
    let _store_lock =
        crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    let mut auth = load_auth_file()?;
    crate::auth::account_store::set_active_account(
        label,
        &auth.anthropic_accounts,
        &mut auth.active_anthropic_account,
        "No account with label '{}' found",
        |account| account.label.as_str(),
    )?;
    save_auth_file(&auth)
}

/// Resolve the shared default while retaining approved external-source precedence.
pub fn load_default_credentials() -> Result<ClaudeCredentials> {
    load_default_credentials_with_source().map(|(credentials, _)| credentials)
}

/// Persist the active account choice to disk (and set the runtime override).
pub fn set_active_account(label: &str) -> Result<()> {
    let _store_lock =
        crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    set_default_account(label)?;
    set_active_account_override(Some(label.to_string()));
    Ok(())
}
