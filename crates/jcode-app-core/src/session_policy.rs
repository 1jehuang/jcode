//! Pure session safety decisions shared by production and formal harnesses.
//!
//! Keep this module dependency-free so Kani can compile the actual production
//! functions without replacing the provider, filesystem, or async runtime.

/// Every replacement client must explicitly carry its current runtime mode.
pub fn reexec_runtime_arg(serverless: bool) -> &'static str {
    if serverless {
        "--serverless"
    } else {
        "--no-serverless"
    }
}

/// Startup defaults may apply only when no explicit routing decision exists.
/// Keep the callback lazy: config loading is unnecessary for explicit routes.
pub fn should_default_to_serverless(
    explicit_serverless: bool,
    no_serverless: bool,
    has_command: bool,
    has_socket: bool,
    default_enabled: impl FnOnce() -> bool,
) -> bool {
    !explicit_serverless && !no_serverless && !has_command && !has_socket && default_enabled()
}

/// Whether a saved local account pin prevents starting a model turn.
///
/// Serverless BYOK resolves credentials remotely and intentionally does not
/// enforce local saved-account labels. This existing exception is explicit,
/// not a proof that remote credential selection preserves local identity.
pub fn saved_account_mismatch(
    expected: Option<&str>,
    observed: Option<&str>,
    serverless_byok: bool,
) -> bool {
    !serverless_byok && expected.is_some() && expected != observed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_modes_override_defaults_without_loading_config() {
        for (serverless, local, command, socket) in [
            (true, false, false, false),
            (false, true, false, false),
            (false, false, true, false),
            (false, false, false, true),
        ] {
            assert!(!should_default_to_serverless(
                serverless,
                local,
                command,
                socket,
                || panic!("explicit routing must not load defaults")
            ));
        }
    }

    #[test]
    fn local_pins_fail_closed_but_byok_remains_a_separate_contract() {
        assert!(saved_account_mismatch(Some("otter"), None, false));
        assert!(saved_account_mismatch(Some("otter"), Some("other"), false));
        assert!(!saved_account_mismatch(Some("otter"), Some("otter"), false));
        assert!(!saved_account_mismatch(None, Some("other"), false));
        assert!(!saved_account_mismatch(Some("otter"), None, true));
    }
}
