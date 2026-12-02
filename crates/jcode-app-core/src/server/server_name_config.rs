// Purpose: Resolve the configured server name from the CLI argument or environment.
use super::*;

pub(super) fn configured_server_name(cli_name: Option<String>) -> Option<String> {
    cli_name
        .as_deref()
        .and_then(normalize_configured_server_name)
        .or_else(configured_server_name_from_env)
}

pub(super) fn configured_server_name_from_env() -> Option<String> {
    [SERVER_NAME_ENV, SERVER_DISPLAY_NAME_ENV]
        .into_iter()
        .find_map(|key| match std::env::var(key) {
            Ok(value) => normalize_configured_server_name(&value),
            Err(std::env::VarError::NotPresent) => None,
            Err(error) => {
                crate::logging::warn(&format!(
                    "Ignoring invalid server name environment {key}: {error}"
                ));
                None
            }
        })
}
