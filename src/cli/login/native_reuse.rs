use super::{Path, Result, auth};

pub(super) fn reuse_claude_code_native_snapshot(
    file_path: &Path,
    was_native_trusted: bool,
    expected_selection: &(Option<String>, Option<String>),
    credentials: auth::claude::ClaudeCredentials,
    before_validation: impl FnOnce(),
) -> Result<bool> {
    let file_source = auth::claude::ExternalClaudeAuthSource::ClaudeCode;
    if crate::config::Config::external_auth_source_allowed_for_path(
        file_source.source_id(),
        file_path,
    ) && auth::claude::load_claude_code_credentials().is_ok_and(|file| {
        file.expires_at > chrono::Utc::now().timestamp_millis()
            || credentials.expires_at <= chrono::Utc::now().timestamp_millis()
    }) {
        anyhow::bail!(
            "A previously trusted Claude Code credentials file takes precedence over the native login. Revoke that file's trust in Jcode's external auth settings, or use its existing login instead. No trust was changed."
        );
    }

    // Validate precedence using an in-memory candidate. A rejected attempt must
    // not import an account, activate it, or change persistent native trust.
    before_validation();
    let selected = auth::claude::load_credentials_with_staged_native(&credentials)?;
    anyhow::ensure!(
        selected.access_token == credentials.access_token
            && selected.refresh_token == credentials.refresh_token,
        "Another trusted Claude credential source is taking precedence over this login. Review Jcode's trusted external auth sources before retrying."
    );

    if credentials.refresh_token.trim().is_empty() {
        anyhow::ensure!(
            matches!(
                jcode_env::var("CLAUDE_CODE_OAUTH_TOKEN"),
                Ok(token) if !token.trim().is_empty()
            ),
            "Claude Code's Keychain credential has no refresh token and cannot be imported."
        );
        eprintln!(
            "Using the Claude Code environment token without copying it; it must remain configured for future sessions."
        );
    }
    anyhow::ensure!(
        &auth::claude::native_import_selection()? == expected_selection,
        "The saved Claude account selection changed during login. Retry to use this native login."
    );
    let native_newly_trusted = retain_native_approval(was_native_trusted, || {})?;
    if !credentials.refresh_token.trim().is_empty() {
        let imported =
            auth::claude::activate_native_credentials_if_unchanged(credentials, expected_selection);
        if let Err(err) = imported {
            // A failed login must not leave behind an approval it granted, or a
            // later CLAUDE_CODE_OAUTH_TOKEN would be used without a prompt.
            if native_newly_trusted {
                crate::config::Config::revoke_external_auth_source(
                    auth::claude::CLAUDE_CODE_NATIVE_AUTH_SOURCE_ID,
                )?;
                auth::AuthStatus::invalidate_cache();
            }
            return Err(err);
        }
    }
    Ok(true)
}

pub(super) fn retain_native_approval(
    was_native_trusted: bool,
    after_check: impl FnOnce(),
) -> Result<bool> {
    anyhow::ensure!(
        !was_native_trusted || auth::claude::native_source_allowed(),
        "Native Claude credential approval was revoked during login. Review external auth settings before retrying."
    );
    after_check();
    // Reuse of earlier approval never writes trust, even if it is revoked now.
    let newly_trusted = !was_native_trusted;
    if newly_trusted {
        auth::claude::trust_native_source()?;
    }
    anyhow::ensure!(
        auth::claude::native_source_allowed(),
        "Native Claude credential approval was revoked during login"
    );
    Ok(newly_trusted)
}
