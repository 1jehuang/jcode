use super::*;

pub(super) fn cursor_source() -> Option<(AuthCredentialSource, String)> {
    if env_var_nonempty("CURSOR_ACCESS_TOKEN") || env_var_nonempty("CURSOR_API_KEY") {
        return Some((
            AuthCredentialSource::EnvironmentVariable,
            "CURSOR_ACCESS_TOKEN / CURSOR_API_KEY environment variable".to_string(),
        ));
    }
    if let Ok(file_path) = crate::auth::cursor::cursor_auth_file_path()
        && file_path.exists()
        && crate::config::Config::external_auth_source_allowed_for_path(
            crate::auth::cursor::CURSOR_AUTH_FILE_SOURCE_ID,
            &file_path,
        )
    {
        return Some((
            AuthCredentialSource::TrustedExternalFile,
            format!("trusted Cursor auth file ({})", file_path.display()),
        ));
    }
    if let Some(source) = crate::auth::cursor::preferred_external_auth_source()
        && matches!(
            source,
            crate::auth::cursor::ExternalCursorAuthSource::CursorVscdb
        )
        && let Ok(path) = source.path()
    {
        return Some((
            AuthCredentialSource::TrustedExternalAppState,
            format!("trusted Cursor app state ({})", path.display()),
        ));
    }
    if config_source("CURSOR_API_KEY", "cursor.env", "~/.config/jcode/cursor.env").is_some() {
        return config_source("CURSOR_API_KEY", "cursor.env", "~/.config/jcode/cursor.env");
    }
    None
}

pub(super) fn copilot_source() -> Option<(AuthCredentialSource, String)> {
    if env_var_nonempty("COPILOT_GITHUB_TOKEN")
        || env_var_nonempty("GH_TOKEN")
        || env_var_nonempty("GITHUB_TOKEN")
    {
        return Some((
            AuthCredentialSource::EnvironmentVariable,
            "COPILOT_GITHUB_TOKEN / GH_TOKEN / GITHUB_TOKEN".to_string(),
        ));
    }

    for source in [
        crate::auth::copilot::ExternalCopilotAuthSource::ConfigJson,
        crate::auth::copilot::ExternalCopilotAuthSource::HostsJson,
        crate::auth::copilot::ExternalCopilotAuthSource::AppsJson,
    ] {
        let path = source.path();
        if path.exists()
            && crate::config::Config::external_auth_source_allowed_for_path(
                source.source_id(),
                &path,
            )
        {
            return Some((
                AuthCredentialSource::TrustedExternalFile,
                format!("trusted Copilot file ({})", path.display()),
            ));
        }
    }

    if crate::auth::external::load_copilot_oauth_token().is_some() {
        return Some((
            AuthCredentialSource::TrustedExternalFile,
            "trusted external auth import".to_string(),
        ));
    }

    if crate::auth::copilot::load_github_token().is_ok() {
        Some((
            AuthCredentialSource::LocalCliSession,
            "gh CLI token fallback".to_string(),
        ))
    } else {
        None
    }
}
