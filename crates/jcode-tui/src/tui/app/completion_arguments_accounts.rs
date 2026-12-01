//! Purpose: suggest account and login arguments on the displaying local host.
//! Invariants: The caller passes the SSH gate before reading account labels.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_accounts.rs
//! ├── crates/jcode-base/src/auth/claude.rs
//! ├── crates/jcode-base/src/auth/codex.rs
//! ├── crates/jcode-base/src/provider_catalog.rs
//! ├── crates/jcode-tui/src/tui/app.rs
//! └── crates/jcode-tui/src/tui/app/completion_candidates.rs
//! Inbound consuming file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_accounts.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs
use crate::tui::app::App;
impl App {
    pub(super) fn account_argument_suggestions(
        &self,
        input: &str,
        prefix: &str,
    ) -> Option<Vec<(String, &'static str)>> {
        if prefix.starts_with("/login ") || prefix.starts_with("/auth ") {
            let base = if prefix.starts_with("/auth ") {
                "/auth"
            } else {
                "/login"
            };
            let mut suggestions = Vec::new();
            if base == "/auth" {
                suggestions.push(("/auth doctor".into(), "Diagnose provider auth issues"));
            }
            suggestions.extend(
                crate::provider_catalog::tui_login_providers()
                    .iter()
                    .map(|provider| (format!("{} {}", base, provider.id), provider.menu_detail)),
            );
            return Some(self.rank_suggestions(input, suggestions));
        }
        if prefix.starts_with("/accounts ") {
            let mut suggestions = vec![
                (
                    "/accounts add".into(),
                    "Choose a provider and add an account",
                ),
                (
                    "/accounts list".into(),
                    "Open all provider/accounts actions",
                ),
                (
                    "/accounts switch".into(),
                    "Use a saved account in this window",
                ),
                (
                    "/accounts default".into(),
                    "Set the default account for new windows",
                ),
                (
                    "/accounts unpin".into(),
                    "This window follows the default account",
                ),
                (
                    "/accounts failover".into(),
                    "Per-window account failover on|off|status",
                ),
                (
                    "/accounts default-provider".into(),
                    "Set preferred default provider",
                ),
                (
                    "/accounts default-model".into(),
                    "Set preferred default model",
                ),
                (
                    "/accounts openai-compatible settings".into(),
                    "Inspect custom OpenAI-compatible settings",
                ),
                (
                    "/accounts openai-compatible api-base".into(),
                    "Set custom OpenAI-compatible API base",
                ),
            ];
            for provider in crate::provider_catalog::login_providers() {
                suggestions.push((
                    format!("/accounts {}", provider.id),
                    "Open this provider's account/settings actions",
                ));
                suggestions.push((
                    format!("/accounts {} settings", provider.id),
                    "Show provider-specific settings",
                ));
                suggestions.push((
                    format!("/accounts {} login", provider.id),
                    "Start or refresh login for this provider",
                ));
            }
            suggestions.push(("/accounts claude add".into(), "Add a new Claude account"));
            suggestions.push(("/accounts openai add".into(), "Add a new OpenAI account"));
            suggestions.push((
                "/accounts openai transport".into(),
                "Set OpenAI transport preference",
            ));
            suggestions.push((
                "/accounts openai effort".into(),
                "Set OpenAI reasoning effort preference",
            ));
            if let Ok(accounts) = crate::auth::claude::list_accounts() {
                for account in accounts {
                    suggestions.push((
                        format!("/accounts claude switch {}", account.label),
                        "Switch to this Claude account",
                    ));
                    suggestions.push((
                        format!("/accounts claude rename {}", account.label),
                        "Rename this Claude account",
                    ));
                    suggestions.push((
                        format!("/accounts claude reauth {}", account.label),
                        "Sign in again to this Claude account",
                    ));
                    suggestions.push((
                        format!("/accounts claude remove {}", account.label),
                        "Remove this saved Claude login",
                    ));
                }
            }
            if let Ok(accounts) = crate::auth::codex::list_accounts() {
                for account in accounts {
                    suggestions.push((
                        format!("/accounts openai switch {}", account.label),
                        "Switch to this OpenAI account",
                    ));
                    suggestions.push((
                        format!("/accounts openai rename {}", account.label),
                        "Rename this OpenAI account",
                    ));
                    suggestions.push((
                        format!("/accounts openai reauth {}", account.label),
                        "Sign in again to this OpenAI account",
                    ));
                    suggestions.push((
                        format!("/accounts openai remove {}", account.label),
                        "Remove this saved OpenAI login",
                    ));
                }
            }
            return Some(self.rank_suggestions(input, suggestions));
        }
        None
    }
}
