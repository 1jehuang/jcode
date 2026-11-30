//! Purpose: Construct the effective MCP child environment while preserving runtime defaults.
//! Invariants: Inherited credential names are filtered before explicit configured values override them; spawn must clear ambient inheritance.
//! Outbound module/file tree:
//! crates/jcode-base/src/mcp/child_env.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/mcp/child_env.rs
//! └── crates/jcode-base/src/mcp/client.rs
use std::collections::HashMap;

/// Filter inherited credentials without breaking PATH/HOME or platform runtime
/// defaults. Configured server env is the explicit opt-in for credentials.
/// This is not a sandbox: unknown secret names and files remain accessible.
pub(super) fn is_sensitive_inherited_env_key(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    [
        "_API_KEY",
        "_TOKEN",
        "_SECRET",
        "_PASSWORD",
        "_CREDENTIALS",
        "_PRIVATE_KEY",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
        || matches!(
            key.as_str(),
            "AWS_ACCESS_KEY_ID"
                | "AWS_SECRET_ACCESS_KEY"
                | "AZURE_CLIENT_SECRET"
                | "GOOGLE_APPLICATION_CREDENTIALS"
        )
}

pub(super) fn mcp_child_env(
    mut inherited: HashMap<String, String>,
    explicit: &HashMap<String, String>,
) -> HashMap<String, String> {
    inherited.retain(|key, _| !is_sensitive_inherited_env_key(key));
    inherited.extend(explicit.clone());
    inherited
}
