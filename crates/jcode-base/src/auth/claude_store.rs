//! Claude auth-container persistence and private lineage reconciliation.
use super::*;

/// Read the jcode auth file, auto-migrating from legacy format if needed.
pub fn load_auth_file() -> Result<JcodeAuthFile> {
    let _store_lock =
        crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    let path = jcode_path()?;
    if !path.exists() {
        return Ok(JcodeAuthFile::default());
    }

    crate::storage::harden_secret_file_permissions(&path);

    let mut auth: JcodeAuthFile = crate::storage::read_json(&path)
        .with_context(|| format!("Could not read jcode credentials from {:?}", path))?;
    grant_lineage::localize(&mut auth, &crate::storage::jcode_dir()?)?;

    if auth.anthropic_accounts.is_empty()
        && let Some(legacy) = auth.anthropic.take()
        && !legacy.access.is_empty()
    {
        crate::logging::info("Migrating legacy single-account auth.json to multi-account format");
        auth.anthropic_accounts.push(AnthropicAccount {
            label: primary_account_label(),
            access: legacy.access,
            refresh: legacy.refresh,
            expires: legacy.expires,
            email: None,
            subscription_type: Some("max".to_string()),
            scopes: Vec::new(),
        });
        auth.active_anthropic_account = Some(primary_account_label());
        save_auth_file(&auth)?;
    }

    if relabel_accounts(&mut auth) {
        crate::logging::info(
            "Renaming Claude accounts to animal labels (claude-otter, claude-fox, ...)",
        );
        save_auth_file(&auth)?;
    }

    Ok(auth)
}

/// Write the jcode auth file (multi-account format).
pub fn save_auth_file(auth: &JcodeAuthFile) -> Result<()> {
    let _store_lock =
        crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    let mut clean = auth.clone();
    clean.grant_lineage = if jcode_path()?.try_exists()? {
        let mut current: JcodeAuthFile = crate::storage::read_json(&jcode_path()?)?;
        grant_lineage::localize(&mut current, &crate::storage::jcode_dir()?)?;
        current.grant_lineage
    } else {
        None
    };
    write_auth_file(&clean)
}

pub(super) fn write_auth_file(auth: &JcodeAuthFile) -> Result<()> {
    let auth_path = jcode_path()?;

    let mut clean = JcodeAuthFile {
        grant_lineage: auth.grant_lineage.clone(),
        anthropic_accounts: auth.anthropic_accounts.clone(),
        active_anthropic_account: auth.active_anthropic_account.clone(),
        anthropic: None,
    };
    grant_lineage::reconcile(&mut clean);

    crate::storage::write_json_secret(&auth_path, &clean)?;
    Ok(())
}

fn captured_account_source(
    auth: &JcodeAuthFile,
    account: &AnthropicAccount,
) -> Result<ClaudeRefreshSource> {
    if account.refresh.is_empty() {
        return Ok(ClaudeRefreshSource::Account(account.label.clone()));
    }
    Ok(ClaudeRefreshSource::Saved(SavedRefresh::capture(
        auth,
        account.clone(),
    )?))
}

pub(crate) fn list_accounts_with_refresh_sources()
-> Result<Vec<(AnthropicAccount, ClaudeRefreshSource)>> {
    let auth = load_auth_file()?;
    auth.anthropic_accounts
        .iter()
        .map(|account| Ok((account.clone(), captured_account_source(&auth, account)?)))
        .collect()
}

/// Load credentials from the active jcode account (multi-account aware).
pub(super) fn load_jcode_credentials() -> Result<(ClaudeCredentials, ClaudeRefreshSource)> {
    let auth = load_auth_file()?;
    if auth.anthropic_accounts.is_empty() {
        anyhow::bail!("No anthropic accounts configured in jcode auth.json");
    }

    let active_label = get_active_account_override()
        .or(auth.active_anthropic_account.clone())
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
        captured_account_source(&auth, account)?,
    ))
}
