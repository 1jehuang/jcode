//! Explicit opt-in gates for one-time imports from other CLI tools.
//!
//! First-run imports can copy large skill trees and secret-bearing MCP
//! environment values into jcode's own config, so they only run when the user
//! explicitly opts in.

/// Opt in to copying skills from Claude Code and Codex CLI on first run.
pub const IMPORT_EXTERNAL_SKILLS_ENV: &str = "JCODE_IMPORT_EXTERNAL_SKILLS";
/// Opt in to importing Codex CLI MCP servers on first run.
pub const IMPORT_CODEX_MCP_ENV: &str = "JCODE_IMPORT_CODEX_MCP";
/// Opt in to copying configured environment values during the Codex MCP import.
pub const IMPORT_CODEX_MCP_ENV_VALUES_ENV: &str = "JCODE_IMPORT_CODEX_MCP_ENV";

pub(crate) fn external_skills_import_enabled() -> bool {
    env_flag_enabled(IMPORT_EXTERNAL_SKILLS_ENV)
}

pub(crate) fn codex_mcp_import_enabled() -> bool {
    env_flag_enabled(IMPORT_CODEX_MCP_ENV)
}

pub(crate) fn codex_mcp_env_import_enabled() -> bool {
    env_flag_enabled(IMPORT_CODEX_MCP_ENV_VALUES_ENV)
}

fn env_flag_enabled(name: &str) -> bool {
    jcode_env::var(name).ok().is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_flags_are_opt_in_and_accept_truthy_values() {
        let _guard = crate::storage::lock_test_env();
        let flag = "JCODE_EXTERNAL_CLI_IMPORT_TEST_FLAG";
        let _removed = jcode_env::EnvVarGuard::remove(flag);
        assert!(!env_flag_enabled(flag));
        let _off = jcode_env::EnvVarGuard::set(flag, "0");
        assert!(!env_flag_enabled(flag));
        let _on = jcode_env::EnvVarGuard::set(flag, " YES ");
        assert!(env_flag_enabled(flag));
    }
}
