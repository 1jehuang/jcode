#[path = "auth_subscription_status.rs"]
mod subscription_status;

#[path = "auth_account_commands.rs"]
mod auth_account_commands;
#[path = "auth_account_picker.rs"]
mod auth_account_picker;
#[path = "auth/auth_muse.rs"]
pub(super) mod auth_muse;
#[path = "auth_progress.rs"]
pub(crate) mod auth_progress;
/// Attempt-scoped Muse event helpers shared with the remote event forwarder.
pub(super) use auth_muse as auth_muse_helpers;
#[path = "auth_types.rs"]
mod auth_types;
pub(crate) use self::auth_account_commands::{
    account_command_from_picker, execute_account_command_local, execute_account_command_remote,
    handle_account_command_remote, handle_auth_command, handle_ssh_usage_command_remote,
    resolve_account_provider_descriptor, save_openai_fast_setting_local,
};
pub(super) use self::auth_types::{AccountCommand, PendingAccountInput, PendingLogin};

use super::*;
use crossterm::event::{KeyCode, KeyModifiers};
use std::sync::Arc;

fn saved_account_route_selection(
    provider_id: &str,
    label: &str,
    current_provider: &str,
    current_model: &str,
    configured_default: Option<&str>,
) -> anyhow::Result<crate::provider::RouteSelection> {
    if !matches!(provider_id, "claude" | "openai") {
        anyhow::bail!("Saved OAuth accounts are not supported for provider {provider_id}");
    }
    let (runtime_key, provider_label, method) = if provider_id == "claude" {
        (
            crate::provider::RuntimeKey::ClaudeOAuth,
            "Claude",
            "claude-oauth",
        )
    } else {
        (
            crate::provider::RuntimeKey::OpenAIOAuth,
            "OpenAI",
            "openai-oauth",
        )
    };
    let same_provider = current_provider.eq_ignore_ascii_case(provider_label)
        || (provider_id == "claude" && current_provider.eq_ignore_ascii_case("anthropic"));
    let configured_model = configured_default
        .and_then(|spec| {
            jcode_provider_core::selection::explicit_model_provider_prefix(spec.trim())
        })
        .filter(|(provider, _, _)| {
            matches!(
                (provider_id, provider),
                ("claude", jcode_provider_core::ActiveProvider::Claude)
                    | ("openai", jcode_provider_core::ActiveProvider::OpenAI)
            )
        })
        .map(|(_, _, model)| model.trim())
        .filter(|model| !model.is_empty());
    let model = if same_provider && !current_model.trim().is_empty() {
        current_model
    } else {
        configured_model
            .or_else(|| crate::auth::lifecycle::default_model_for_provider(provider_id))
            .ok_or_else(|| anyhow::anyhow!("No default model is configured for {provider_label}"))?
    };
    Ok(crate::provider::RouteSelection {
        model: model.to_string(),
        runtime_key,
        api_method: format!("{method}@{label}"),
        provider_label: provider_label.to_string(),
        detail: format!("Saved account {label}"),
    })
}

#[cfg(test)]
#[path = "saved_account_route_tests.rs"]
mod saved_account_route_tests;

impl App {
    pub(super) fn open_auth_browser(url: &str) -> bool {
        // Honors --no-browser/NO_BROWSER/JCODE_NO_BROWSER and never opens real
        // browser windows from test binaries (login flows are exercised by TUI
        // tests; without this guard a test run pops OAuth pages on the
        // developer's desktop).
        super::helpers::open_path_or_url_detached(url).is_ok()
    }

    fn record_oauth_preflight(
        provider_id: &str,
        browser_opened: bool,
        callback_target: Option<&str>,
        callback_available: Option<bool>,
    ) -> String {
        let mut notices = Vec::new();
        if !browser_opened {
            crate::telemetry::record_auth_surface_blocked_reason(
                provider_id,
                "oauth",
                crate::auth::login_diagnostics::AuthFailureReason::BrowserOpenFailed.label(),
            );
            notices.push("This machine could not open a browser automatically.".to_string());
        }
        if matches!(callback_available, Some(false)) {
            crate::telemetry::record_auth_surface_blocked_reason(
                provider_id,
                "oauth",
                crate::auth::login_diagnostics::AuthFailureReason::CallbackPortUnavailable.label(),
            );
            if let Some(target) = callback_target {
                notices.push(format!(
                    "Local callback target {} is unavailable, so jcode is using manual-safe paste completion instead.",
                    target
                ));
            } else {
                notices.push(
                    "The local callback listener is unavailable, so jcode is using manual-safe paste completion instead."
                        .to_string(),
                );
            }
        }
        if !notices.is_empty() {
            notices.push(format!(
                "If login still fails, run jcode auth doctor {} for a guided diagnosis.",
                provider_id
            ));
        }
        notices.join("\n")
    }

    pub(super) fn show_auth_status(&mut self) {
        let status = crate::auth::AuthStatus::check();
        let validation = crate::auth::validation::load_all();
        let icon = |state: crate::auth::AuthState| match state {
            crate::auth::AuthState::Available => "ok",
            crate::auth::AuthState::Expired => "needs attention",
            crate::auth::AuthState::NotConfigured => "not configured",
        };
        let providers = crate::provider_catalog::auth_status_login_providers();
        let mut rows: Vec<[String; 5]> = vec![[
            "Provider".to_string(),
            "Status".to_string(),
            "Method".to_string(),
            "Health".to_string(),
            "Validation".to_string(),
        ]];
        for provider in providers {
            let assessment = status.assessment_for_provider(provider);
            rows.push([
                provider.display_name.to_string(),
                icon(assessment.state).to_string(),
                assessment.method_detail.to_string(),
                assessment.health_summary(),
                validation
                    .get(provider.id)
                    .map(crate::auth::validation::format_record_label)
                    .unwrap_or_else(|| "not validated".to_string()),
            ]);
        }
        let mut widths = [0usize; 5];
        for row in &rows {
            for (i, cell) in row.iter().enumerate() {
                widths[i] = widths[i].max(cell.chars().count());
            }
        }
        let mut message = String::from("Authentication Status:\n\n");
        for row in &rows {
            let line = row
                .iter()
                .enumerate()
                .map(|(i, cell)| format!("{:width$}", cell, width = widths[i]))
                .collect::<Vec<_>>()
                .join("  ");
            message.push_str(line.trim_end());
            message.push('\n');
        }
        message.push_str(
            "\nUse /login <provider> to authenticate. /login jcode is for curated jcode subscription access; /account opens the provider/account management center, /account <provider> settings shows provider-specific controls, and /auth doctor or /account <provider> doctor shows recovery steps.",
        );
        self.push_display_message(DisplayMessage::system(message));
    }

    pub(super) fn show_interactive_login(&mut self) {
        crate::telemetry::record_setup_step_once("login_picker_opened");
        self.open_login_picker_inline();
        self.set_status_notice("Login: choose a provider");
    }

    pub(super) fn show_interactive_logout(&mut self) {
        self.open_logout_picker_inline();
        self.set_status_notice("Logout: choose a provider");
    }

    pub(super) fn start_logout_provider(
        &mut self,
        provider: crate::provider_catalog::LoginProviderDescriptor,
    ) {
        use crate::provider_catalog::LoginProviderTarget;

        if matches!(provider.target, LoginProviderTarget::Jcode) {
            self.start_jcode_account_logout();
            return;
        }

        let result: anyhow::Result<String> = (|| match provider.target {
            LoginProviderTarget::Jcode => unreachable!("handled above"),
            LoginProviderTarget::Claude => {
                let removed = crate::auth::claude::clear_accounts()?;
                Ok(format!("Logged out of {} Anthropic account(s).", removed))
            }
            LoginProviderTarget::ClaudeApiKey => {
                Self::clear_api_key_login("ANTHROPIC_API_KEY", "anthropic.env")?;
                Ok("Logged out of Anthropic API key.".to_string())
            }
            LoginProviderTarget::OpenAi => {
                let removed = crate::auth::codex::clear_accounts()?;
                Ok(format!("Logged out of {} OpenAI account(s).", removed))
            }
            LoginProviderTarget::OpenAiApiKey => {
                Self::clear_api_key_login("OPENAI_API_KEY", "openai.env")?;
                Ok("Logged out of OpenAI API key.".to_string())
            }
            LoginProviderTarget::OpenRouter => {
                Self::clear_api_key_login("OPENROUTER_API_KEY", "openrouter.env")?;
                Ok("Logged out of OpenRouter API key.".to_string())
            }
            LoginProviderTarget::Bedrock => {
                Self::clear_api_key_login(
                    crate::provider::bedrock::API_KEY_ENV,
                    crate::provider::bedrock::ENV_FILE,
                )?;
                Ok("Logged out of Bedrock API key.".to_string())
            }
            LoginProviderTarget::Azure => {
                Self::clear_api_key_login(
                    crate::auth::azure::API_KEY_ENV,
                    crate::auth::azure::ENV_FILE,
                )?;
                crate::provider_catalog::save_env_value_to_env_file(
                    crate::auth::azure::USE_ENTRA_ENV,
                    crate::auth::azure::ENV_FILE,
                    None,
                )?;
                Ok("Logged out of Azure OpenAI API key / Entra configuration.".to_string())
            }
            LoginProviderTarget::OpenAiCompatible(profile) => {
                // Native Muse subscription credentials live in auth::muse's own
                // JSON store, not in profile env files; clear them there.
                if auth_muse::is_muse_subscription_profile(profile) {
                    auth_muse::logout_provider()
                } else {
                    let resolved =
                        crate::provider_catalog::resolve_openai_compatible_profile(profile);
                    Self::clear_api_key_login(&resolved.api_key_env, &resolved.env_file)?;
                    crate::provider_catalog::save_env_value_to_env_file(
                        crate::provider_catalog::OPENAI_COMPAT_LOCAL_ENABLED_ENV,
                        &resolved.env_file,
                        None,
                    )?;
                    Ok(format!("Logged out of {} API key.", resolved.display_name))
                }
            }
            LoginProviderTarget::Cursor => {
                crate::auth::cursor::clear_api_key()?;
                Ok("Logged out of Cursor API key.".to_string())
            }
            LoginProviderTarget::Gemini => {
                crate::auth::gemini::clear_tokens()?;
                Ok("Logged out of Gemini.".to_string())
            }
            _ => Ok(format!(
                "Logout for {} is not automated yet. Remove its saved API key or external CLI session from /account {} settings.",
                provider.display_name, provider.id
            )),
        })();

        match result {
            Ok(message) => {
                crate::auth::AuthStatus::invalidate_cache();
                self.push_display_message(DisplayMessage::system(message));
                self.set_status_notice(format!("Logout: {}", provider.display_name));
            }
            Err(err) => {
                self.push_display_message(DisplayMessage::error(format!(
                    "Failed to log out of {}: {}",
                    provider.display_name, err
                )));
                self.set_status_notice("Logout failed");
            }
        }
    }

    pub(super) fn start_logout_all(&mut self) {
        let mut summary: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();

        match crate::auth::claude::clear_accounts() {
            Ok(removed) if removed > 0 => summary.push(format!("{} Anthropic account(s)", removed)),
            Ok(_) => {}
            Err(err) => errors.push(format!("Anthropic: {}", err)),
        }
        match crate::auth::codex::clear_accounts() {
            Ok(removed) if removed > 0 => summary.push(format!("{} OpenAI account(s)", removed)),
            Ok(_) => {}
            Err(err) => errors.push(format!("OpenAI: {}", err)),
        }

        Self::clear_api_key_logout_summary(
            &mut summary,
            &mut errors,
            "jcode subscription API key",
            crate::subscription_catalog::JCODE_API_KEY_ENV,
            crate::subscription_catalog::JCODE_ENV_FILE,
        );
        for env_key in [
            crate::subscription_catalog::JCODE_API_BASE_ENV,
            crate::subscription_catalog::JCODE_ACCOUNT_ID_ENV,
            crate::subscription_catalog::JCODE_ACCOUNT_EMAIL_ENV,
            crate::subscription_catalog::JCODE_TIER_ENV,
        ] {
            if let Err(err) = crate::provider_catalog::save_env_value_to_env_file(
                env_key,
                crate::subscription_catalog::JCODE_ENV_FILE,
                None,
            ) {
                errors.push(format!("jcode subscription {}: {}", env_key, err));
            }
        }

        Self::clear_api_key_logout_summary(
            &mut summary,
            &mut errors,
            "Anthropic API key",
            "ANTHROPIC_API_KEY",
            "anthropic.env",
        );
        Self::clear_api_key_logout_summary(
            &mut summary,
            &mut errors,
            "OpenAI API key",
            "OPENAI_API_KEY",
            "openai.env",
        );
        Self::clear_api_key_logout_summary(
            &mut summary,
            &mut errors,
            "OpenRouter API key",
            "OPENROUTER_API_KEY",
            "openrouter.env",
        );
        Self::clear_api_key_logout_summary(
            &mut summary,
            &mut errors,
            "Bedrock API key",
            crate::provider::bedrock::API_KEY_ENV,
            crate::provider::bedrock::ENV_FILE,
        );
        Self::clear_api_key_logout_summary(
            &mut summary,
            &mut errors,
            "Azure OpenAI API key",
            crate::auth::azure::API_KEY_ENV,
            crate::auth::azure::ENV_FILE,
        );
        if let Err(err) = crate::provider_catalog::save_env_value_to_env_file(
            crate::auth::azure::USE_ENTRA_ENV,
            crate::auth::azure::ENV_FILE,
            None,
        ) {
            errors.push(format!("Azure OpenAI Entra config: {}", err));
        }
        for profile in crate::provider_catalog::openai_compatible_profiles() {
            // Native Muse subscription credentials live in auth::muse's own JSON
            // store, not in a profile env file; clear them there instead of the
            // generic API-key path.
            if auth_muse::is_muse_subscription_profile(*profile) {
                auth_muse::logout_all(&mut summary, &mut errors);
                continue;
            }
            let resolved = crate::provider_catalog::resolve_openai_compatible_profile(*profile);
            Self::clear_api_key_logout_summary(
                &mut summary,
                &mut errors,
                &format!("{} API key", resolved.display_name),
                &resolved.api_key_env,
                &resolved.env_file,
            );
            if let Err(err) = crate::provider_catalog::save_env_value_to_env_file(
                crate::provider_catalog::OPENAI_COMPAT_LOCAL_ENABLED_ENV,
                &resolved.env_file,
                None,
            ) {
                errors.push(format!(
                    "{} local endpoint config: {}",
                    resolved.display_name, err
                ));
            }
        }
        let cursor_configured = crate::auth::cursor::load_api_key().is_ok();
        match crate::auth::cursor::clear_api_key() {
            Ok(()) if cursor_configured => summary.push("Cursor API key".to_string()),
            Ok(()) => {}
            Err(err) => errors.push(format!("Cursor API key: {}", err)),
        }
        match crate::auth::gemini::clear_tokens() {
            Ok(()) => summary.push("Gemini".to_string()),
            Err(err) => errors.push(format!("Gemini: {}", err)),
        }

        crate::auth::AuthStatus::invalidate_cache();

        let message = if summary.is_empty() {
            "No automated logins to clear.".to_string()
        } else {
            format!("Logged out of: {}.", summary.join(", "))
        };
        self.push_display_message(DisplayMessage::system(message));

        if errors.is_empty() {
            self.set_status_notice("Logout: all providers");
        } else {
            self.push_display_message(DisplayMessage::error(format!(
                "Some logouts failed: {}",
                errors.join("; ")
            )));
            self.set_status_notice("Logout: completed with errors");
        }
    }

    fn clear_api_key_login(env_key: &str, env_file: &str) -> anyhow::Result<()> {
        crate::provider_catalog::save_env_value_to_env_file(env_key, env_file, None)
    }

    fn clear_api_key_logout_summary(
        summary: &mut Vec<String>,
        errors: &mut Vec<String>,
        label: &str,
        env_key: &str,
        env_file: &str,
    ) {
        let configured =
            crate::provider_catalog::load_env_value_from_env_or_config(env_key, env_file).is_some();
        match Self::clear_api_key_login(env_key, env_file) {
            Ok(()) if configured => summary.push(label.to_string()),
            Ok(()) => {}
            Err(err) => errors.push(format!("{}: {}", label, err)),
        }
    }

    pub(super) fn start_login_provider(
        &mut self,
        provider: crate::provider_catalog::LoginProviderDescriptor,
    ) {
        crate::telemetry::record_provider_selected(provider.id);
        crate::logging::event_info(
            "login_started",
            vec![
                ("provider_id", provider.id.to_string()),
                ("auth_kind", provider.auth_kind.label().to_string()),
            ],
        );
        match provider.target {
            crate::provider_catalog::LoginProviderTarget::AutoImport => {
                match crate::external_auth::pending_external_auth_review_candidates() {
                    Ok(candidates) if candidates.is_empty() => {
                        self.push_display_message(DisplayMessage::system(
                            "No importable external logins were found.".to_string(),
                        ));
                        self.set_status_notice("Login: no external imports found");
                    }
                    Ok(candidates) => {
                        self.push_display_message(DisplayMessage::system(
                            crate::external_auth::format_external_auth_review_candidates_markdown(
                                &candidates,
                            ),
                        ));
                        self.set_status_notice("Login: choose sources to import");
                        self.pending_login = Some(PendingLogin::AutoImportSelection { candidates });
                    }
                    Err(err) => {
                        self.push_display_message(DisplayMessage::error(format!(
                            "Failed to inspect external login sources: {}",
                            err
                        )));
                        self.set_status_notice("Login: auto import failed");
                    }
                }
            }
            crate::provider_catalog::LoginProviderTarget::Jcode => self.start_jcode_login(),
            crate::provider_catalog::LoginProviderTarget::Claude => self.start_claude_login(),
            crate::provider_catalog::LoginProviderTarget::ClaudeApiKey => {
                self.start_anthropic_api_key_login()
            }
            crate::provider_catalog::LoginProviderTarget::OpenAi => self.start_openai_login(),
            crate::provider_catalog::LoginProviderTarget::OpenAiApiKey => {
                self.start_openai_api_key_login()
            }
            crate::provider_catalog::LoginProviderTarget::OpenRouter => {
                self.start_openrouter_login()
            }
            crate::provider_catalog::LoginProviderTarget::Bedrock => self.start_bedrock_login(),
            crate::provider_catalog::LoginProviderTarget::Azure => self.start_azure_login(),
            crate::provider_catalog::LoginProviderTarget::OpenAiCompatible(profile) => {
                if auth_muse::is_muse_subscription_profile(profile) {
                    self.start_muse_subscription_login();
                } else {
                    self.start_openai_compatible_profile_login(profile)
                }
            }
            crate::provider_catalog::LoginProviderTarget::Cursor => self.start_cursor_login(),
            crate::provider_catalog::LoginProviderTarget::GrokBuild => {
                self.start_grok_build_login()
            }
            crate::provider_catalog::LoginProviderTarget::Copilot => self.start_copilot_login(),
            crate::provider_catalog::LoginProviderTarget::Gemini => self.start_gemini_login(),
            crate::provider_catalog::LoginProviderTarget::Antigravity => {
                self.start_antigravity_login()
            }
            crate::provider_catalog::LoginProviderTarget::Google => {
                crate::telemetry::record_auth_surface_blocked(
                    provider.id,
                    provider.auth_kind.label(),
                );
                self.push_display_message(DisplayMessage::error(
                    "Google/Gmail login is only available from the CLI right now. Run jcode login --provider google."
                        .to_string(),
                ));
            }
        }
    }

    fn begin_pending_login(&mut self, pending: PendingLogin) {
        if let Some((provider, method)) = pending.telemetry_context() {
            crate::telemetry::record_auth_started(&provider, &method);
        }
        self.pending_login = Some(pending);
    }

    pub(super) fn start_claude_login(&mut self) {
        let label = crate::auth::claude::login_target_label(None)
            .unwrap_or_else(|_| crate::auth::claude::primary_account_label());
        self.start_claude_login_for_account(&label);
    }

    pub(super) fn start_jcode_login(&mut self) {
        self.upsert_login_progress_card(
            auth_progress::JCODE_LOGIN_TITLE,
            "Jcode login: requesting browser approval...".to_string(),
        );
        self.set_status_notice("Jcode account: requesting browser approval");
        let session_id = self.session.id.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.push_display_message(DisplayMessage::error(
                "Jcode account login requires the async runtime.".to_string(),
            ));
            return;
        };
        handle.spawn(async move {
            use crate::subscription_api::{
                ActivationOutcome, PollingBackoff, TokenPollOutcome,
            };
            use std::time::Duration;

            let publish = |message: String, status: &'static str| {
                crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(
                    crate::bus::UiActivity::background(
                        Some(session_id.clone()),
                        message,
                        Some(status),
                    ),
                ));
            };
            let client = crate::provider::shared_http_client();
            let api_base = crate::subscription_api::configured_api_base();
            let device = match crate::subscription_api::request_device_authorization(
                &client,
                &api_base,
                None,
            )
            .await
            {
                Ok(device) => device,
                Err(error) => {
                    publish(
                        format!(
                            "Jcode Account Login\n\nCould not start browser approval: {}\n\nRetry /account jcode login. No credential was saved.",
                            error
                        ),
                        "Jcode account login failed",
                    );
                    return;
                }
            };

            let opened = App::open_auth_browser(&device.verification_uri_complete);
            let card = auth_progress::encode_device_login_card(
                "Jcode",
                &device.verification_uri_complete,
                None,
                false,
                opened,
                "Waiting for browser approval",
                "Approve the request in your browser",
                "No email or API key is requested in the terminal.",
            );
            crate::bus::Bus::global().publish(crate::bus::BusEvent::LoginCompleted(
                crate::bus::LoginCompleted {
                    provider: "jcode_code".to_string(),
                    success: true,
                    message: card,
                },
            ));

            let approved = {
                let deadline = tokio::time::Instant::now()
                    + Duration::from_secs(device.expires_in.max(device.interval));
                let mut backoff = PollingBackoff::new(Duration::from_secs(device.interval));
                loop {
                    let delay = backoff.delay();
                    if tokio::time::Instant::now() + delay >= deadline {
                        break Err("Browser approval timed out. No credential was saved.".to_string());
                    }
                    tokio::time::sleep(delay).await;
                    match crate::subscription_api::poll_device_token_once(
                        &client,
                        &api_base,
                        &device.device_code,
                    )
                    .await
                    {
                        Ok(TokenPollOutcome::Pending) => backoff.on_pending(),
                        Ok(TokenPollOutcome::SlowDown { retry_after }) => {
                            backoff.on_slow_down(retry_after)
                        }
                        Ok(TokenPollOutcome::Approved(key)) => break Ok(key),
                        Ok(TokenPollOutcome::Expired) => break Err(
                            "The browser approval expired or was already exchanged. Start a new login."
                                .to_string(),
                        ),
                        Ok(TokenPollOutcome::Denied) => break Err(
                            "Jcode account login was canceled or denied in the browser."
                                .to_string(),
                        ),
                        Err(error) if error.is_temporary() => backoff.on_offline_error(),
                        Err(error) => break Err(error.to_string()),
                    }
                }
            };
            let approved = match approved {
                Ok(approved) => approved,
                Err(error) => {
                    publish(
                        format!("Jcode Account Login\n\n{error}\n\nRetry /account jcode login."),
                        "Jcode account login stopped",
                    );
                    return;
                }
            };

            if let Err(error) = crate::subscription_catalog::persist_account_credentials(
                &approved.api_key,
                Some(&approved.account_id),
                Some(&approved.email),
                Some(&approved.tier),
            ) {
                publish(
                    format!("Jcode Account Login\n\nBrowser approval succeeded, but secure credential persistence failed: {error}"),
                    "Jcode account credential save failed",
                );
                return;
            }
            crate::auth::AuthStatus::invalidate_cache();
            publish(
                format!(
                    "Jcode Account Approved\n\nSigned in as {}. The API key is stored with owner-only permissions. Finish setting your monthly spending limit in the browser; Jcode is checking /v1/me...",
                    approved.email
                ),
                "Jcode account: waiting for spending limit",
            );

            match crate::subscription_api::poll_for_paid_activation(
                &client,
                &api_base,
                &approved.api_key,
                crate::subscription_api::ACTIVATION_TIMEOUT,
                Duration::from_secs(device.interval.max(2)),
            )
            .await
            {
                ActivationOutcome::Active(me) => {
                    let message = format!(
                        "Jcode Account Ready\n\nHosted models are enabled for {} with a ${:.2} monthly spending limit. Models are being refreshed automatically.\n\nUsage: /usage\nManage limit: /account jcode manage\nLogout: /account jcode logout",
                        me.email,
                        me.usage.budget_usd
                    );
                    publish(message.clone(), "Jcode hosted models ready");

                    // The device flow used to stop after saving the credential and
                    // publishing a status message. Unlike every other login flow it
                    // never told the App that authentication had completed, so the
                    // running provider retained its pre-login routes until the user
                    // manually ran /refresh-model-list. Route activation also powers
                    // model-switch availability checks, which made every newly shown
                    // hosted model appear unavailable in that stale runtime.
                    crate::bus::Bus::global().publish(
                        crate::bus::BusEvent::LoginCompleted(crate::bus::LoginCompleted {
                            provider: "jcode".to_string(),
                            success: true,
                            message,
                        }),
                    );
                }
                ActivationOutcome::Canceled(_) => publish(
                    "Jcode Account Login\n\nBilling setup was canceled. The valid account key remains saved, but hosted usage is not enabled.\n\nStatus: /usage\nManage limit: /account jcode manage\nLogout: /account jcode logout".to_string(),
                    "Jcode hosted billing not active",
                ),
                ActivationOutcome::TimedOut { last_error_was_offline } => publish(
                    format!(
                        "Jcode Account Login\n\nA spending limit was not confirmed before timeout{}. The valid account key remains saved.\n\nStatus: /usage\nManage limit: /account jcode manage\nLogout: /account jcode logout",
                        if last_error_was_offline { " because the API remained unreachable" } else { "" }
                    ),
                    "Jcode hosted billing setup pending",
                ),
                ActivationOutcome::Revoked | ActivationOutcome::Denied => {
                    let _ = crate::subscription_catalog::clear_account_credentials();
                    publish(
                        "Jcode Account Login\n\nThe issued key was revoked or denied during activation checks. Local credentials were cleared. Retry /account jcode login.".to_string(),
                        "Jcode account key rejected",
                    );
                }
            }
        });
    }

    pub(super) fn open_jcode_account_management(&mut self) {
        let url = crate::subscription_catalog::JCODE_ACCOUNT_URL;
        let opened = Self::open_auth_browser(url);
        self.push_display_message(DisplayMessage::system(format!(
            "Jcode Account Management\n\n{}{}",
            url,
            if opened {
                "\n\nOpened in your browser."
            } else {
                "\n\nThe browser could not be opened automatically. Open the public URL above manually."
            }
        )));
        self.set_status_notice("Jcode account management");
    }

    pub(super) fn start_jcode_account_logout(&mut self) {
        self.set_status_notice("Jcode account: logging out");
        let session_id = self.session.id.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            let result = crate::subscription_catalog::clear_account_credentials();
            match result {
                Ok(()) => self.push_display_message(DisplayMessage::system(
                    "Jcode account credentials and cache were cleared locally. Remote revocation could not be attempted without the async runtime."
                        .to_string(),
                )),
                Err(error) => self.push_display_message(DisplayMessage::error(format!(
                    "Failed to clear local Jcode account credentials: {error}"
                ))),
            }
            return;
        };
        handle.spawn(async move {
            let api_key = crate::subscription_catalog::configured_api_key();
            let remote = if let Some(api_key) = api_key.as_deref() {
                crate::subscription_api::revoke_current_key(
                    &crate::provider::shared_http_client(),
                    &crate::subscription_api::configured_api_base(),
                    api_key,
                )
                .await
            } else {
                Ok(())
            };
            let local = crate::subscription_catalog::clear_account_credentials();
            crate::auth::AuthStatus::invalidate_cache();
            let message = match local {
                Err(error) => format!(
                    "Jcode Account Logout\n\nFailed to securely clear local credentials: {error}"
                ),
                Ok(()) => match (api_key.is_some(), remote) {
                    (false, _) => "Jcode Account Logout\n\nNo local credential was present. Local account cache is clear.".to_string(),
                    (true, Ok(())) => "Jcode Account Logout\n\nThe current key was revoked. Local credentials and account cache were securely cleared.".to_string(),
                    (true, Err(crate::subscription_api::AccountApiError::Unauthorized)) => "Jcode Account Logout\n\nThe key was already revoked. Local credentials and account cache were securely cleared.".to_string(),
                    (true, Err(crate::subscription_api::AccountApiError::Offline(_))) => "Jcode Account Logout\n\nLocal credentials and account cache were securely cleared. The API was offline, so remote revocation could not be confirmed.".to_string(),
                    (true, Err(error)) => format!("Jcode Account Logout\n\nLocal credentials and account cache were securely cleared. Remote revocation could not be confirmed: {error}"),
                },
            };
            crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(
                crate::bus::UiActivity::background(
                    Some(session_id),
                    message,
                    Some("Jcode account logout complete"),
                ),
            ));
        });
    }

    pub(super) fn start_claude_login_for_account(&mut self, label: &str) {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use sha2::{Digest, Sha256};

        let verifier: String = {
            use rand::Rng;
            const CHARSET: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
            let mut rng = rand::rng();
            (0..64)
                .map(|_| {
                    let idx = rng.random_range(0..CHARSET.len());
                    CHARSET[idx] as char
                })
                .collect()
        };

        let mut hasher = Sha256::new();
        hasher.update(verifier.as_bytes());
        let hash = hasher.finalize();
        let challenge = URL_SAFE_NO_PAD.encode(hash);

        // Try a loopback callback first so the user never has to copy/paste the
        // authorization code (mirrors the OpenAI/Gemini flows). Claude uses the
        // PKCE verifier as the OAuth `state`, so we wait for that on the
        // listener. If binding fails we fall back to manual paste with the
        // hosted redirect page.
        let callback_listener = crate::auth::oauth::bind_callback_listener(0).ok();
        let callback_port = callback_listener
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map(|addr| addr.port());
        let callback_available = callback_listener.is_some() && callback_port.is_some();

        let (auth_url, redirect_uri) = match callback_port {
            Some(port) if callback_available => {
                let redirect_uri = format!("http://localhost:{}/callback", port);
                let auth_url =
                    crate::auth::oauth::claude_auth_url(&redirect_uri, &challenge, &verifier);
                (auth_url, redirect_uri)
            }
            _ => {
                let redirect_uri = crate::auth::oauth::claude::REDIRECT_URI.to_string();
                let auth_url =
                    crate::auth::oauth::claude_auth_url(&redirect_uri, &challenge, &verifier);
                (auth_url, redirect_uri)
            }
        };
        let qr_section = jcode_terminal_prompt::qr::markdown_section_for_tui(
            &auth_url,
            "Scan this on another device if this machine has no browser:",
        )
        .map(|section| format!("\n\n{section}"))
        .unwrap_or_default();

        let browser_opened = Self::open_auth_browser(&auth_url);
        let preflight = Self::record_oauth_preflight(
            "claude",
            browser_opened,
            callback_port.map(|p| format!("localhost:{}", p)).as_deref(),
            Some(callback_available),
        );

        // Spawn the loopback waiter. On success it publishes LoginCompleted just
        // like the manual paste path, so onboarding and account UI react
        // identically.
        if let (Some(listener), true) = (callback_listener, callback_available) {
            let verifier_clone = verifier.clone();
            let label_clone = label.to_string();
            let redirect_clone = redirect_uri.clone();
            tokio::spawn(async move {
                match Self::claude_login_callback(
                    verifier_clone,
                    label_clone,
                    redirect_clone,
                    listener,
                )
                .await
                {
                    Ok(msg) => {
                        crate::logging::info(&format!("Claude login: {}", msg));
                        Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                            provider: "claude".to_string(),
                            success: true,
                            message: msg,
                        }));
                    }
                    Err(e) => {
                        crate::logging::info(&format!(
                            "Claude automatic callback did not complete: {}",
                            e
                        ));
                    }
                }
            });
        }

        let callback_line = if callback_available {
            "Waiting for the browser callback... (this completes automatically)\n".to_string()
        } else {
            "After logging in, copy the callback URL or authorization code and paste it here.\n"
                .to_string()
        };
        let details = format!(
            "{}{}{}{}",
            if preflight.is_empty() {
                String::new()
            } else {
                format!("{preflight}\n")
            },
            callback_line,
            if preflight.is_empty() {
                String::new()
            } else {
                "Manual-safe fallback is already active here.\n".to_string()
            },
            qr_section.trim_start_matches('\n')
        );

        self.show_oauth_login_progress(
            auth_progress::CLAUDE_LOGIN_TITLE,
            "Claude",
            Some(label),
            &auth_url,
            browser_opened,
            callback_available,
            "Paste callback URL or code here if needed",
            &details,
        );
        if callback_available {
            self.set_status_notice(format!("Login [{}]: waiting...", label));
        } else {
            self.set_status_notice(format!("Login [{}]: paste code...", label));
        }
        self.begin_pending_login(PendingLogin::ClaudeAccount {
            verifier,
            label: label.to_string(),
            redirect_uri: if callback_available {
                Some(redirect_uri)
            } else {
                None
            },
        });
    }

    async fn claude_login_callback(
        verifier: String,
        label: String,
        redirect_uri: String,
        listener: tokio::net::TcpListener,
    ) -> Result<String, String> {
        // Claude uses the PKCE verifier as the OAuth `state` value.
        let code = tokio::time::timeout(
            std::time::Duration::from_secs(300),
            crate::auth::oauth::wait_for_callback_async_on_listener(listener, &verifier),
        )
        .await
        .map_err(|_| "Login timed out after 5 minutes. Please try again.".to_string())?
        .map_err(|e| format!("Callback failed: {}", e))?;

        Self::claude_token_exchange(verifier, code, &label, Some(redirect_uri)).await
    }

    pub(super) fn switch_account(&mut self, label: &str) {
        self.switch_saved_oauth_account("claude", label);
    }

    fn switch_saved_oauth_account(&mut self, provider_id: &str, label: &str) {
        let selection = match saved_account_route_selection(
            provider_id,
            label,
            self.provider.name(),
            &self.provider.model(),
            crate::config::config().provider.default_model.as_deref(),
        ) {
            Ok(selection) => selection,
            Err(error) => {
                self.push_display_message(DisplayMessage::error(format!(
                    "Failed to select saved account {label}: {error}"
                )));
                return;
            }
        };
        let model_request = selection.routed_model_spec();
        if let Err(error) = self.provider.set_route_selection(&selection) {
            self.push_display_message(DisplayMessage::error(format!(
                "Failed to switch {} account: {}",
                selection.provider_label, error
            )));
            return;
        }
        // Reset upstream conversation state and persist the qualified account
        // route, not just the process-wide saved-login preference.
        self.finalize_model_switch(&model_request);
        let saved = if provider_id == "claude" {
            crate::auth::claude::set_active_account(label)
        } else {
            crate::auth::codex::set_active_account(label)
        };
        if let Err(error) = saved {
            self.push_display_message(DisplayMessage::error(format!(
                "Selected {} account {} for this session, but could not save the active login: {}",
                selection.provider_label, label, error
            )));
        } else {
            self.push_display_message(DisplayMessage::system(format!(
                "Switched to {} account {}.",
                selection.provider_label, label
            )));
        }
        crate::auth::AuthStatus::invalidate_cache();
        let provider = self.provider.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                provider.invalidate_credentials().await;
            });
        }
        self.set_context_limit_and_sync_budget(self.provider.context_window());
    }

    pub(super) fn switch_account_by_label(&mut self, label: &str) {
        let has_anthropic = crate::auth::claude::list_accounts()
            .unwrap_or_default()
            .iter()
            .any(|account| account.label == label);
        let has_openai = crate::auth::codex::list_accounts()
            .unwrap_or_default()
            .iter()
            .any(|account| account.label == label);

        match (has_anthropic, has_openai) {
            (true, false) => self.switch_account(label),
            (false, true) => self.switch_openai_account(label),
            (true, true) => self.push_display_message(DisplayMessage::error(format!(
                "Account label {} exists for both Anthropic and OpenAI. Use /account switch {} or /account openai switch {} explicitly.",
                label, label, label
            ))),
            (false, false) => self.push_display_message(DisplayMessage::error(format!(
                "No Anthropic or OpenAI account with label {} found.",
                label
            ))),
        }
    }

    pub(super) fn remove_account(&mut self, label: &str) {
        match crate::auth::claude::remove_account(label) {
            Ok(()) => {
                self.push_display_message(DisplayMessage::system(format!(
                    "Removed Anthropic account {}.",
                    label
                )));
            }
            Err(e) => {
                self.push_display_message(DisplayMessage::error(format!(
                    "Failed to remove account: {}",
                    e
                )));
            }
        }
    }

    pub(super) fn switch_openai_account(&mut self, label: &str) {
        self.switch_saved_oauth_account("openai", label);
    }

    pub(super) fn remove_openai_account(&mut self, label: &str) {
        match crate::auth::codex::remove_account(label) {
            Ok(()) => {
                self.push_display_message(DisplayMessage::system(format!(
                    "Removed OpenAI account {}.",
                    label
                )));
            }
            Err(e) => {
                self.push_display_message(DisplayMessage::error(format!(
                    "Failed to remove OpenAI account: {}",
                    e
                )));
            }
        }
    }

    fn start_openai_login(&mut self) {
        let label = crate::auth::codex::login_target_label(None)
            .unwrap_or_else(|_| crate::auth::codex::primary_account_label());
        self.start_openai_login_for_account(&label);
    }

    pub(super) fn start_openai_login_for_account(&mut self, label: &str) {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use sha2::{Digest, Sha256};

        let verifier: String = {
            use rand::Rng;
            const CHARSET: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
            let mut rng = rand::rng();
            (0..64)
                .map(|_| {
                    let idx = rng.random_range(0..CHARSET.len());
                    CHARSET[idx] as char
                })
                .collect()
        };

        let mut hasher = Sha256::new();
        hasher.update(verifier.as_bytes());
        let hash = hasher.finalize();
        let challenge = URL_SAFE_NO_PAD.encode(hash);

        let state: String = {
            let bytes: [u8; 16] = rand::random();
            hex::encode(bytes)
        };

        let port = crate::auth::oauth::openai::DEFAULT_PORT;
        let redirect_uri = crate::auth::oauth::openai::redirect_uri(port);
        let auth_url = crate::auth::oauth::openai_auth_url_with_prompt(
            &redirect_uri,
            &challenge,
            &state,
            Some("login"),
        );
        let qr_section = jcode_terminal_prompt::qr::markdown_section_for_tui(
            &auth_url,
            "Scan this on another device if this machine has no browser, then paste the full callback URL here:",
        )
        .map(|section| format!("\n\n{section}"))
        .unwrap_or_default();

        let callback_listener = crate::auth::oauth::bind_callback_listener(port).ok();
        let callback_available = callback_listener.is_some();
        let browser_opened = Self::open_auth_browser(&auth_url);
        let label_owned = label.to_string();

        if let Some(listener) = callback_listener {
            let verifier_clone = verifier.clone();
            let state_clone = state.clone();
            let label_clone = label_owned.clone();
            tokio::spawn(async move {
                match Self::openai_login_callback(
                    verifier_clone,
                    state_clone,
                    Some(label_clone),
                    listener,
                )
                .await
                {
                    Ok(msg) => {
                        crate::logging::info(&format!("OpenAI login: {}", msg));
                        Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                            provider: "openai".to_string(),
                            success: true,
                            message: msg,
                        }));
                    }
                    Err(e) => {
                        crate::logging::info(&format!(
                            "OpenAI automatic callback did not complete: {}",
                            e
                        ));
                    }
                }
            });
        }

        let callback_line = if callback_available {
            format!(
                "Waiting for callback on localhost:{}... (this will complete automatically)\n",
                port
            )
        } else {
            format!(
                "Local callback port localhost:{} is unavailable, so finish in any browser and paste the full callback URL here.\n",
                port
            )
        };
        let preflight = Self::record_oauth_preflight(
            "openai",
            browser_opened,
            Some(&format!("localhost:{}", port)),
            Some(callback_available),
        );

        let device_fallback_cancelled = if !browser_opened || !callback_available {
            let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            Self::spawn_openai_device_fallback(
                label_owned.clone(),
                std::sync::Arc::clone(&cancelled),
            );
            Some(cancelled)
        } else {
            None
        };

        self.show_openai_login_progress(
            label,
            &auth_url,
            browser_opened,
            callback_available,
            &format!("{preflight}\n{callback_line}\nIf Continue is disabled, wait for the page to finish loading.\nPaste the full callback URL or query string to finish from another device.{qr_section}"),
        );
        self.set_status_notice(format!("Login [{}]: waiting...", label));
        self.begin_pending_login(PendingLogin::OpenAiAccount {
            verifier,
            label: label.to_string(),
            expected_state: state,
            redirect_uri,
            device_fallback_cancelled,
        });
    }

    /// Automatically try OpenAI's device-code flow when browser launch or the
    /// localhost:1455 callback listener is unavailable (e.g. headless/SSH/busy port).
    /// If device-code auth is unavailable or disabled on the account, stays silent
    /// so the already-displayed manual callback URL card remains active.
    fn spawn_openai_device_fallback(
        label: String,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            use std::sync::atomic::Ordering;

            let device = match crate::auth::oauth::start_openai_device_login().await {
                Ok(device) => device,
                Err(err) => {
                    crate::logging::info(&format!(
                        "OpenAI device-code fallback unavailable (keeping manual callback): {}",
                        err
                    ));
                    return;
                }
            };
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            let clipboard_ok = super::helpers::copy_to_clipboard(&device.user_code);
            let qr_section = jcode_terminal_prompt::qr::markdown_section_for_tui(
                &device.verification_url,
                "Scan this on a phone or another device to enter the code:",
            )
            .map(|section| format!("\n\n{section}"))
            .unwrap_or_default();
            let details = format!(
                "Account: {label}\n\nOpen {} on any browser or phone and enter code `{}`.\nYou can still paste a manual OAuth callback URL here if preferred.{qr_section}",
                device.verification_url, device.user_code
            );
            let card = auth_progress::encode_device_login_card(
                "OpenAI",
                &device.verification_url,
                Some(&device.user_code),
                clipboard_ok,
                false,
                "Waiting for OpenAI approval (or paste callback URL)",
                "Paste callback URL here if needed · /cancel",
                &details,
            );
            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                provider: "openai_device_code".to_string(),
                success: true,
                message: card,
            }));

            let interval = std::time::Duration::from_secs(device.interval.max(1));
            loop {
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                match crate::auth::oauth::poll_openai_device_login_at(
                    crate::auth::oauth::openai::AUTH_BASE,
                    &device.device_auth_id,
                    &device.user_code,
                )
                .await
                {
                    Ok(Some((code, verifier))) => {
                        if cancelled.load(Ordering::Acquire) {
                            return;
                        }
                        match crate::auth::oauth::exchange_openai_code(
                            &code,
                            &verifier,
                            crate::auth::oauth::openai::DEVICE_REDIRECT_URI,
                        )
                        .await
                        {
                            Ok(tokens) => {
                                if cancelled.load(Ordering::Acquire) {
                                    return;
                                }
                                match crate::auth::oauth::save_openai_tokens_for_account(
                                    &tokens, &label,
                                ) {
                                    Ok(()) => {
                                        Bus::global().publish(BusEvent::LoginCompleted(
                                            LoginCompleted {
                                                provider: "openai".to_string(),
                                                success: true,
                                                message: format!(
                                                    "Successfully logged in to OpenAI! (account: {})",
                                                    label
                                                ),
                                            },
                                        ));
                                    }
                                    Err(err) => {
                                        Bus::global().publish(BusEvent::LoginCompleted(
                                            LoginCompleted {
                                                provider: "openai".to_string(),
                                                success: false,
                                                message: format!("Failed to save tokens: {}", err),
                                            },
                                        ));
                                    }
                                }
                            }
                            Err(err) => {
                                crate::logging::info(&format!(
                                    "OpenAI device-code token exchange failed: {}",
                                    err
                                ));
                                Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                    provider: "openai".to_string(),
                                    success: false,
                                    message: format!("OpenAI device login failed: {}", err),
                                }));
                            }
                        }
                        return;
                    }
                    Ok(None) => {
                        if chrono::Utc::now().timestamp_millis() >= device.expires_at_ms {
                            crate::logging::info("OpenAI device-code fallback expired.");
                            return;
                        }
                        tokio::time::sleep(interval).await;
                    }
                    Err(err) => {
                        crate::logging::info(&format!(
                            "OpenAI device-code polling stopped: {}",
                            err
                        ));
                        return;
                    }
                }
            }
        });
    }

    async fn openai_login_callback(
        verifier: String,
        expected_state: String,
        label: Option<String>,
        listener: tokio::net::TcpListener,
    ) -> Result<String, String> {
        let port = crate::auth::oauth::openai::DEFAULT_PORT;
        let redirect_uri = crate::auth::oauth::openai::redirect_uri(port);
        let code = tokio::time::timeout(
            std::time::Duration::from_secs(300),
            crate::auth::oauth::wait_for_callback_async_on_listener(listener, &expected_state),
        )
        .await
        .map_err(|_| "Login timed out after 5 minutes. Please try again.".to_string())?
        .map_err(|e| format!("Callback failed: {}", e))?;

        Self::openai_token_exchange(verifier, code, label, None, &redirect_uri).await
    }

    async fn openai_token_exchange(
        verifier: String,
        input: String,
        label: Option<String>,
        expected_state: Option<String>,
        redirect_uri: &str,
    ) -> Result<String, String> {
        let oauth_tokens = if let Some(expected_state) = expected_state {
            crate::auth::oauth::exchange_openai_callback_input(
                &verifier,
                input.trim(),
                &expected_state,
                redirect_uri,
            )
            .await
            .map_err(|e| e.to_string())?
        } else {
            crate::auth::oauth::exchange_openai_code(&input, &verifier, redirect_uri)
                .await
                .map_err(|e| e.to_string())?
        };

        let label = label.unwrap_or_else(crate::auth::codex::primary_account_label);
        crate::auth::oauth::save_openai_tokens_for_account(&oauth_tokens, &label)
            .map_err(|e| format!("Failed to save tokens: {}", e))?;

        Ok(format!(
            "Successfully logged in to OpenAI! (account: {})",
            label
        ))
    }

    fn start_gemini_login(&mut self) {
        let (verifier, challenge) = crate::auth::oauth::generate_pkce_public();
        let state = crate::auth::oauth::generate_state_public();

        let callback_listener = crate::auth::oauth::bind_callback_listener(0).ok();
        let maybe_redirect_uri = callback_listener
            .as_ref()
            .and_then(|listener| listener.local_addr().ok())
            .map(|addr| format!("http://127.0.0.1:{}/oauth2callback", addr.port()));

        let auth_setup: anyhow::Result<(String, Option<String>, String)> =
            if let Some(redirect_uri) = maybe_redirect_uri {
                crate::auth::gemini::build_web_auth_url(&redirect_uri, &challenge, &state)
                    .map(|auth_url| (auth_url, Some(state.clone()), redirect_uri))
            } else {
                crate::auth::gemini::build_manual_auth_url(
                    "https://codeassist.google.com/authcode",
                    &challenge,
                    &state,
                )
                .map(|auth_url| {
                    (
                        auth_url,
                        None,
                        "https://codeassist.google.com/authcode".to_string(),
                    )
                })
            };

        let (auth_url, pending_state, redirect_uri) = match auth_setup {
            Ok(values) => values,
            Err(e) => {
                self.push_display_message(DisplayMessage::error(format!(
                    "Gemini login is unavailable: {}",
                    e
                )));
                self.set_status_notice("Login: failed");
                return;
            }
        };

        let qr_section = jcode_terminal_prompt::qr::markdown_section_for_tui(
            &auth_url,
            "Scan this on another device if this machine has no browser, then paste the callback URL or authorization code here:",
        )
        .map(|section| format!("\n\n{section}"))
        .unwrap_or_default();

        let browser_opened = Self::open_auth_browser(&auth_url);
        let callback_available = callback_listener.is_some() && pending_state.is_some();

        if let (Some(listener), Some(expected_state)) = (callback_listener, pending_state.clone()) {
            let redirect_clone = redirect_uri.clone();
            let verifier_clone = verifier.clone();
            tokio::spawn(async move {
                let code = tokio::time::timeout(
                    std::time::Duration::from_secs(300),
                    crate::auth::oauth::wait_for_callback_async_on_listener(
                        listener,
                        &expected_state,
                    ),
                )
                .await
                .map_err(|_| "Login timed out after 5 minutes. Please try again.".to_string())
                .and_then(|result| result.map_err(|e| format!("Callback failed: {}", e)));

                match code {
                    Ok(code) => {
                        match crate::auth::gemini::exchange_callback_code(
                            &code,
                            &verifier_clone,
                            &redirect_clone,
                        )
                        .await
                        {
                            Ok(tokens) => {
                                let msg = if let Some(email) = tokens.email {
                                    format!(
                                        "Successfully logged in to Gemini! (account: {})",
                                        email
                                    )
                                } else {
                                    "Successfully logged in to Gemini!".to_string()
                                };
                                Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                    provider: "gemini".to_string(),
                                    success: true,
                                    message: msg,
                                }));
                            }
                            Err(e) => {
                                let message = format!("Gemini login failed: {}", e);
                                crate::logging::info(&format!(
                                    "Gemini automatic callback did not complete: {}",
                                    e
                                ));
                                Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                    provider: "gemini".to_string(),
                                    success: false,
                                    message,
                                }));
                            }
                        }
                    }
                    Err(e) => {
                        crate::logging::info(&format!(
                            "Gemini automatic callback did not complete: {}",
                            e
                        ));
                        Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                            provider: "gemini".to_string(),
                            success: false,
                            message: format!("Gemini login failed: {}", e),
                        }));
                    }
                }
            });
        }

        let callback_line = if callback_available {
            format!(
                "Waiting for callback on {}... (this will complete automatically)\n",
                redirect_uri
            )
        } else {
            "Finish login in any browser, then paste the callback URL or authorization code here.\n"
                .to_string()
        };
        let preflight = Self::record_oauth_preflight(
            "gemini",
            browser_opened,
            Some(&redirect_uri),
            Some(callback_available),
        );

        let details = format!(
            "{}{}{}{}",
            if preflight.is_empty() {
                String::new()
            } else {
                format!("{preflight}\n")
            },
            callback_line,
            if preflight.is_empty() {
                String::new()
            } else {
                "Manual-safe fallback is already active here.\n".to_string()
            },
            qr_section.trim_start_matches('\n')
        );

        self.show_oauth_login_progress(
            auth_progress::GEMINI_LOGIN_TITLE,
            "Gemini",
            None,
            &auth_url,
            browser_opened,
            callback_available,
            "Paste callback URL or code here if needed",
            &details,
        );
        self.set_status_notice("Login: waiting...");
        self.begin_pending_login(PendingLogin::Gemini {
            verifier,
            expected_state: pending_state,
            redirect_uri,
        });
    }

    fn start_openrouter_login(&mut self) {
        self.start_api_key_login(
            "OpenRouter",
            "https://openrouter.ai/keys",
            "openrouter.env",
            "OPENROUTER_API_KEY",
            None,
            None,
            false,
            None,
        );
    }

    fn start_bedrock_login(&mut self) {
        self.start_api_key_login(
            "AWS Bedrock",
            "https://console.aws.amazon.com/bedrock/home#/api-keys",
            crate::provider::bedrock::ENV_FILE,
            crate::provider::bedrock::API_KEY_ENV,
            Some("us.amazon.nova-micro-v1:0"),
            Some(
                "Region: us-east-2 (default for TUI onboarding; use CLI login for another region)",
            ),
            false,
            None,
        );
    }

    fn start_openai_api_key_login(&mut self) {
        self.start_api_key_login(
            "OpenAI API",
            "https://platform.openai.com/api-keys",
            "openai.env",
            "OPENAI_API_KEY",
            None,
            Some("https://api.openai.com/v1"),
            false,
            None,
        );
    }

    fn start_anthropic_api_key_login(&mut self) {
        self.start_api_key_login(
            "Anthropic API",
            "https://console.anthropic.com/settings/keys",
            "anthropic.env",
            "ANTHROPIC_API_KEY",
            None,
            Some("https://api.anthropic.com"),
            false,
            None,
        );
    }

    fn start_openai_compatible_profile_login(
        &mut self,
        profile: crate::provider_catalog::OpenAiCompatibleProfile,
    ) {
        if profile.id == crate::provider_catalog::OPENAI_COMPAT_PROFILE.id {
            let resolved = crate::provider_catalog::resolve_openai_compatible_profile(profile);
            self.push_display_message(DisplayMessage::system(format!(
                "{} Endpoint\n\n\
                 Setup docs: {}\n\
                 Current API base: {}\n\n\
                 Paste the API base below. Press Enter to keep the current value, or type /cancel to abort.",
                resolved.display_name, resolved.setup_url, resolved.api_base
            )));
            self.set_status_notice("Login: API base...");
            self.pending_login = Some(PendingLogin::OpenAiCompatibleApiBase { profile });
            return;
        }

        self.start_openai_compatible_key_login(profile);
    }

    fn start_openai_compatible_key_login(
        &mut self,
        profile: crate::provider_catalog::OpenAiCompatibleProfile,
    ) {
        let resolved = crate::provider_catalog::resolve_openai_compatible_profile(profile);
        self.start_api_key_login(
            &resolved.display_name,
            &resolved.setup_url,
            &resolved.env_file,
            &resolved.api_key_env,
            resolved.default_model.as_deref(),
            Some(&resolved.api_base),
            !resolved.requires_api_key,
            Some(profile),
        );
    }

    pub(super) fn start_auto_api_key_login(&mut self) {
        self.push_display_message(DisplayMessage::system(
            "Paste an API key\n\n\
             Provider is detected automatically for Anthropic, OpenAI, OpenRouter, Gemini, xAI, Groq, Hugging Face, Cerebras, Fireworks, Perplexity, Together, NVIDIA NIM, Bedrock, and more.\n\n\
             Paste your key below, or /cancel."
                .to_string(),
        ));
        self.set_status_notice("Login: paste any API key...");
        self.begin_pending_login(PendingLogin::AutoApiKey);
    }

    fn validate_and_save_detected_api_key(
        &mut self,
        provider: crate::provider_catalog::LoginProviderDescriptor,
        key: String,
        auto_detected: bool,
    ) {
        let provider_id = provider.id.to_string();
        let display_name = provider.display_name.to_string();
        crate::logging::event_info(
            "login_api_key_save_attempt",
            vec![
                ("provider_id", provider_id.clone()),
                ("provider", display_name.clone()),
                ("auth_method", "api_key".to_string()),
                ("auto_detected", auto_detected.to_string()),
                ("input_len", key.len().to_string()),
            ],
        );

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            match crate::auth::api_key_login::save_api_key_for_provider(provider, &key) {
                Ok(saved) => {
                    if let Some(profile) = saved.openai_compatible_profile {
                        crate::provider_catalog::apply_openai_compatible_profile_env(Some(profile));
                    }
                    let verb = if auto_detected {
                        "Detected and saved"
                    } else {
                        "Saved"
                    };
                    Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                        provider: provider_id,
                        success: true,
                        message: format!(
                            "✓ {verb} {display_name} API key.\nUse /model to switch models."
                        ),
                    }));
                }
                Err(err) => {
                    self.push_display_message(DisplayMessage::error(format!(
                        "Failed to save {display_name} API key: {err}"
                    )));
                    self.pending_login = Some(PendingLogin::AutoApiKey);
                }
            }
            return;
        };

        self.pending_login = Some(PendingLogin::Exchanging {
            provider: provider_id.clone(),
        });
        let action_label = if auto_detected {
            format!("Detected {display_name} · verifying key...")
        } else {
            format!("Verifying {display_name} key...")
        };
        self.set_status_notice(action_label);

        handle.spawn(async move {
            let validation =
                crate::auth::api_key_login::validate_api_key_for_provider(provider, &key).await;
            match validation {
                crate::auth::api_key_login::ApiKeyValidationOutcome::Rejected { status, detail } => {
                    let detail_suffix = detail
                        .map(|d| format!(": {d}"))
                        .unwrap_or_default();
                    Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                        provider: provider_id,
                        success: false,
                        message: format!(
                            "{display_name} rejected that API key (HTTP {status}{detail_suffix}). Check the key and run /login key to try again."
                        ),
                    }));
                }
                crate::auth::api_key_login::ApiKeyValidationOutcome::Verified
                | crate::auth::api_key_login::ApiKeyValidationOutcome::Unverified { .. } => {
                    let verified = matches!(
                        validation,
                        crate::auth::api_key_login::ApiKeyValidationOutcome::Verified
                    );
                    match crate::auth::api_key_login::save_api_key_for_provider(provider, &key) {
                        Ok(saved) => {
                            if saved.provider_id == "bedrock" {
                                crate::provider::activation::select_initial_runtime_provider_key(
                                    "bedrock",
                                );
                            }
                            if let Some(profile) = saved.openai_compatible_profile {
                                crate::provider_catalog::apply_openai_compatible_profile_env(
                                    Some(profile),
                                );
                            }
                            let headline = match (auto_detected, verified) {
                                (true, true) => {
                                    format!("✓ Detected and verified {display_name} API key.")
                                }
                                (false, true) => {
                                    format!("✓ Verified and saved {display_name} API key.")
                                }
                                (true, false) => format!(
                                    "✓ Detected and saved {display_name} API key (could not verify online)."
                                ),
                                (false, false) => format!(
                                    "✓ Saved {display_name} API key (could not verify online)."
                                ),
                            };
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: provider_id,
                                success: true,
                                message: format!(
                                    "{headline}\nRefreshing models automatically. Use /model to switch."
                                ),
                            }));
                        }
                        Err(err) => {
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: provider_id,
                                success: false,
                                message: format!("Failed to save {display_name} API key: {err}"),
                            }));
                        }
                    }
                }
            }
        });
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "API-key login setup passes provider-specific metadata assembled at call sites"
    )]
    fn start_api_key_login(
        &mut self,
        provider: &str,
        docs_url: &str,
        env_file: &str,
        key_name: &str,
        default_model: Option<&str>,
        endpoint: Option<&str>,
        api_key_optional: bool,
        openai_compatible_profile: Option<crate::provider_catalog::OpenAiCompatibleProfile>,
    ) {
        let heading = if api_key_optional {
            format!("{provider} (Local Endpoint)")
        } else if provider.ends_with("API Key") {
            provider.to_string()
        } else if provider.ends_with("API") {
            format!("{provider} Key")
        } else {
            format!("{provider} API Key")
        };
        let mut lines = vec![heading, String::new()];
        if api_key_optional && let Some(endpoint) = endpoint {
            lines.push(format!("Endpoint: {endpoint}"));
        }
        if !docs_url.is_empty() && !docs_url.contains("#openai-compatible-providers") {
            lines.push(format!("Get a key: {docs_url}"));
        }
        if let Some(model) = default_model {
            lines.push(format!("Default model: {model}"));
        }
        if lines.len() > 2 {
            lines.push(String::new());
        }
        lines.push(if api_key_optional {
            "Paste a key if your endpoint requires one, press Enter to skip, or /cancel."
                .to_string()
        } else {
            "Paste your API key below, or /cancel.".to_string()
        });
        self.push_display_message(DisplayMessage::system(lines.join("\n")));
        self.set_status_notice(if api_key_optional {
            "Login: optional key..."
        } else {
            "Login: paste key..."
        });
        let provider_id = openai_compatible_profile
            .map(|profile| profile.id.to_string())
            .unwrap_or_else(|| match key_name {
                crate::subscription_catalog::JCODE_API_KEY_ENV => "jcode".to_string(),
                "OPENROUTER_API_KEY" => "openrouter".to_string(),
                _ => provider.to_ascii_lowercase().replace(' ', "-"),
            });
        let auth_method = if api_key_optional {
            "local_endpoint"
        } else {
            "api_key"
        };
        self.begin_pending_login(PendingLogin::ApiKeyProfile {
            provider_id,
            provider: provider.to_string(),
            auth_method: auth_method.to_string(),
            docs_url: docs_url.to_string(),
            env_file: env_file.to_string(),
            key_name: key_name.to_string(),
            default_model: default_model.map(|m| m.to_string()),
            endpoint: endpoint.map(|value| value.to_string()),
            api_key_optional,
            openai_compatible_profile,
        });
    }

    fn start_azure_login(&mut self) {
        self.push_display_message(DisplayMessage::system(
            "Azure OpenAI Login\n\n\
             jcode uses Azure OpenAI's /openai/v1 API with either Microsoft Entra ID or an API key.\n\n\
             Enter your Azure OpenAI endpoint, for example https://your-resource.openai.azure.com, or type /cancel to abort."
                .to_string(),
        ));
        self.set_status_notice("Login: Azure endpoint...");
        self.begin_pending_login(PendingLogin::AzureEndpoint);
    }

    fn start_cursor_login(&mut self) {
        crate::telemetry::record_auth_started("cursor", "api_key");

        self.push_display_message(DisplayMessage::system(
            "Cursor API Key\n\n\
             Get your API key from: https://cursor.com/settings\n\
             (Dashboard > Integrations > User API Keys)\n\n\
             jcode will save it securely and use the native Cursor HTTPS transport.\n\n\
             Paste your API key below, or type /cancel to abort."
                .to_string(),
        ));
        self.set_status_notice("Login: paste cursor key...");
        self.begin_pending_login(PendingLogin::CursorApiKey);
    }

    fn start_grok_build_login(&mut self) {
        self.set_status_notice("Grok Build: preparing sign-in...");
        self.begin_pending_login(PendingLogin::GrokBuild);
        self.upsert_login_progress_card(
            auth_progress::GROK_BUILD_LOGIN_TITLE,
            "Grok Build login: requesting xAI device code...\nType /cancel to abort.".to_string(),
        );

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                provider: "grok-build".to_string(),
                success: false,
                message: "Grok Build login requires the async runtime.".to_string(),
            }));
            return;
        };
        handle.spawn(async move {
            let client = crate::provider::shared_http_client();
            let authorization = match crate::auth::grok_build::initiate_device_login(&client).await {
                Ok(authorization) => authorization,
                Err(error) => {
                    Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                        provider: "grok-build".to_string(),
                        success: false,
                        message: format!("Failed to start Grok Build login: {error:#}"),
                    }));
                    return;
                }
            };
            let url = authorization
                .verification_uri_complete
                .as_deref()
                .unwrap_or(&authorization.verification_uri);
            let clipboard_ok = super::helpers::copy_to_clipboard(&authorization.user_code);
            let browser_opened = Self::open_auth_browser(url);
            let qr_section = jcode_terminal_prompt::qr::markdown_section_for_tui(
                url,
                "Scan this on another device to open the xAI verification page:",
            )
            .map(|section| format!("\n\n{section}"))
            .unwrap_or_default();
            let details = format!(
                "Confirm code `{}` in your browser. You do not need to install the Grok CLI.{qr_section}",
                authorization.user_code
            );
            let card = auth_progress::encode_device_login_card(
                "xAI",
                url,
                Some(&authorization.user_code),
                clipboard_ok,
                browser_opened,
                "Waiting for xAI browser approval",
                "Type /cancel to abort",
                &details,
            );
            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                provider: "grok_build_code".to_string(),
                success: true,
                message: card,
            }));

            match crate::auth::grok_build::complete_device_login(&client, &authorization).await {
                Ok(()) => {
                    Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                        provider: "grok-build".to_string(),
                        success: true,
                        message: "Grok Build login complete. Jcode is refreshing the provider and model list."
                            .to_string(),
                    }));
                }
                Err(error) => {
                    Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                        provider: "grok-build".to_string(),
                        success: false,
                        message: format!("Grok Build login failed: {error}"),
                    }));
                }
            }
        });
    }

    fn start_antigravity_login(&mut self) {
        // Antigravity models run through the official `agy` CLI, which keeps its
        // own sign-in. Drive its login so chat requests actually authenticate.
        if let Some(cli) = crate::auth::antigravity::official_cli_path() {
            match Self::spawn_antigravity_cli_login(&cli) {
                Ok((auth_url, input)) => {
                    let browser_opened = Self::open_auth_browser(&auth_url);
                    let details = "Sign in with Google, then paste the authorization code, or the full URL of the page you land on, here.\n";
                    self.show_oauth_login_progress(
                        auth_progress::ANTIGRAVITY_LOGIN_TITLE,
                        "Antigravity",
                        None,
                        &auth_url,
                        browser_opened,
                        false,
                        "Paste authorization code or callback URL here",
                        details,
                    );
                    self.set_status_notice("Login: antigravity waiting...");
                    self.begin_pending_login(PendingLogin::AntigravityCli { input });
                }
                Err(e) => {
                    self.push_display_message(DisplayMessage::error(format!(
                        "Antigravity login could not start `agy acp --login`: {e}. Run it in a terminal instead."
                    )));
                    self.set_status_notice("Login: failed");
                }
            }
            return;
        }
        let (verifier, challenge) = crate::auth::oauth::generate_pkce_public();
        let expected_state = crate::auth::oauth::generate_state_public();
        let port = crate::auth::antigravity::DEFAULT_PORT;
        let redirect_uri = crate::auth::antigravity::redirect_uri(port);

        let auth_url = match crate::auth::antigravity::build_auth_url(
            &redirect_uri,
            &challenge,
            &expected_state,
        ) {
            Ok(url) => url,
            Err(e) => {
                self.push_display_message(DisplayMessage::error(format!(
                    "Antigravity login is unavailable: {}",
                    e
                )));
                self.set_status_notice("Login: failed");
                return;
            }
        };

        let qr_section = jcode_terminal_prompt::qr::markdown_section_for_tui(
            &auth_url,
            "Scan this on another device if this machine has no browser, then paste the full callback URL or query string here:",
        )
        .map(|section| format!("\n\n{section}"))
        .unwrap_or_default();

        let callback_listener = crate::auth::oauth::bind_callback_listener(port).ok();
        let callback_available = callback_listener.is_some();
        let browser_opened = Self::open_auth_browser(&auth_url);

        if let Some(listener) = callback_listener {
            let verifier_clone = verifier.clone();
            let expected_state_clone = expected_state.clone();
            let redirect_clone = redirect_uri.clone();
            tokio::spawn(async move {
                let code = tokio::time::timeout(
                    std::time::Duration::from_secs(300),
                    crate::auth::oauth::wait_for_callback_async_on_listener(
                        listener,
                        &expected_state_clone,
                    ),
                )
                .await
                .map_err(|_| "Login timed out after 5 minutes. Please try again.".to_string())
                .and_then(|result| result.map_err(|e| format!("Callback failed: {}", e)));

                match code {
                    Ok(code) => {
                        match Self::antigravity_token_exchange(
                            verifier_clone,
                            code,
                            Some(expected_state_clone),
                            redirect_clone,
                        )
                        .await
                        {
                            Ok(msg) => {
                                Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                    provider: "antigravity".to_string(),
                                    success: true,
                                    message: msg,
                                }));
                            }
                            Err(e) => {
                                Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                    provider: "antigravity".to_string(),
                                    success: false,
                                    message: format!("Antigravity login failed: {}", e),
                                }));
                            }
                        }
                    }
                    Err(e) => {
                        crate::logging::info(&format!(
                            "Antigravity automatic callback did not complete: {}",
                            e
                        ));
                    }
                }
            });
        }

        let callback_line = if callback_available {
            format!(
                "Waiting for callback on {}... (this will complete automatically)\n",
                redirect_uri
            )
        } else {
            format!(
                "Local callback port {} is unavailable, so finish in any browser and paste the full callback URL or query string here.\n",
                redirect_uri
            )
        };
        let preflight = Self::record_oauth_preflight(
            "antigravity",
            browser_opened,
            Some(&redirect_uri),
            Some(callback_available),
        );
        let manual_hint = "If the browser ends on a loopback/callback error page, copy the full URL from the address bar and paste it here immediately.\n";

        let details = format!(
            "{}{}{}{}{}",
            if preflight.is_empty() {
                String::new()
            } else {
                format!("{preflight}\n")
            },
            callback_line,
            manual_hint,
            if preflight.is_empty() {
                String::new()
            } else {
                "Manual-safe fallback is already active here.\n".to_string()
            },
            qr_section.trim_start_matches('\n')
        );

        self.show_oauth_login_progress(
            auth_progress::ANTIGRAVITY_LOGIN_TITLE,
            "Antigravity",
            None,
            &auth_url,
            browser_opened,
            callback_available,
            "Paste callback URL or query string here if needed",
            &details,
        );
        self.set_status_notice("Login: antigravity waiting...");
        self.begin_pending_login(PendingLogin::Antigravity {
            verifier,
            expected_state,
            redirect_uri,
        });
    }

    /// Start `agy acp --login`, return its OAuth URL and a channel that feeds
    /// the pasted code to its stdin. Completion is published on the bus.
    fn spawn_antigravity_cli_login(
        cli: &std::path::Path,
    ) -> anyhow::Result<(String, std::sync::mpsc::Sender<String>)> {
        use std::io::{BufRead, Read, Write};
        let mut child = std::process::Command::new(cli)
            .args(["acp", "--login"])
            .env("BROWSER", "true")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("no stdout"))?;
        let mut stderr = child.stderr.take();
        let (url_tx, url_rx) = std::sync::mpsc::channel::<String>();
        let (out_tx, out_rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut sent = false;
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                let t = line.trim();
                if !sent && t.starts_with("https://") {
                    let _ = url_tx.send(t.to_string());
                    sent = true;
                } else if sent && !t.is_empty() && !t.starts_with("Then paste") {
                    let _ = out_tx.send(t.to_string());
                }
            }
        });
        let url = match url_rx.recv_timeout(std::time::Duration::from_secs(15)) {
            Ok(url) => url,
            Err(_) => {
                let _ = child.kill();
                anyhow::bail!("agy did not print a login URL");
            }
        };
        let (code_tx, code_rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let result = match code_rx.recv_timeout(std::time::Duration::from_secs(900)) {
                Ok(code) => writeln!(stdin, "{}", code.trim()).and_then(|_| stdin.flush()),
                Err(_) => {
                    let _ = child.kill();
                    Err(std::io::Error::other("login cancelled or timed out"))
                }
            };
            drop(stdin);
            let status = child.wait();
            let mut err = String::new();
            if let Some(mut e) = stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
            let out: Vec<String> = out_rx.try_iter().collect();
            let detail = out
                .iter()
                .map(String::as_str)
                .chain(err.lines().map(str::trim))
                .filter(|l| !l.is_empty())
                .last()
                .unwrap_or("")
                .to_string();
            let ok = result.is_ok() && status.as_ref().is_ok_and(|s| s.success());
            let message = if ok {
                "Successfully logged in to Antigravity via the official agy CLI.".to_string()
            } else {
                format!(
                    "Antigravity login failed: {}",
                    if detail.is_empty() {
                        result.err().map_or("agy exited with an error".into(), |e| e.to_string())
                    } else {
                        detail
                    }
                )
            };
            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                provider: "antigravity".to_string(),
                success: ok,
                message,
            }));
        });
        Ok((url, code_tx))
    }

    async fn antigravity_token_exchange(
        verifier: String,
        input: String,
        expected_state: Option<String>,
        redirect_uri: String,
    ) -> Result<String, String> {
        let trimmed = input.trim();
        let tokens =
            if antigravity_input_requires_state_validation(trimmed, expected_state.as_deref()) {
                crate::auth::antigravity::exchange_callback_input(
                    &verifier,
                    trimmed,
                    expected_state.as_deref(),
                    &redirect_uri,
                )
                .await
            } else {
                crate::auth::antigravity::exchange_callback_code(trimmed, &verifier, &redirect_uri)
                    .await
            }
            .map_err(|e| e.to_string())?;

        let mut msg = if let Some(email) = tokens.email.as_deref() {
            format!(
                "Successfully logged in to Antigravity! (account: {})",
                email
            )
        } else {
            "Successfully logged in to Antigravity!".to_string()
        };
        if let Some(project_id) = tokens.project_id.as_deref() {
            msg.push_str(&format!(" (project: {})", project_id));
        }
        if crate::auth::antigravity::official_cli_available() {
            msg.push_str(
                "\nNote: Antigravity models run through the official `agy` CLI, which keeps its own sign-in. If requests fail with \"not signed in\", run `agy acp --login` in a terminal.",
            );
        }
        Ok(msg)
    }

    pub(super) fn handle_login_input(&mut self, pending: PendingLogin, input: String) {
        let trimmed = input.trim();
        if trimmed == "/cancel" {
            if matches!(&pending, PendingLogin::Exchanging { .. }) {
                self.set_status_notice("Login exchange is running. Wait for completion.");
                self.pending_login = Some(pending);
                return;
            }
            // Signal the Muse subscription background task (if any) and drop
            // its credential slot: no late progress, error, or approval event
            // is accepted afterwards, and nothing is ever persisted.
            if let PendingLogin::MuseSubscription {
                cancelled,
                approved,
                ..
            } = &pending
            {
                cancelled.store(true, std::sync::atomic::Ordering::Release);
                if let Ok(mut slot) = approved.lock() {
                    *slot = None;
                }
            }
            if let PendingLogin::OpenAiAccount {
                device_fallback_cancelled: Some(cancelled),
                ..
            } = &pending
            {
                cancelled.store(true, std::sync::atomic::Ordering::Release);
            }
            if let Some((provider, method)) = pending.telemetry_context() {
                crate::telemetry::record_auth_cancelled(&provider, &method);
            }
            let replaced =
                auth_progress::login_card_title_for_pending(&pending).is_some_and(|title| {
                    self.finish_login_progress(title, format!("{title} cancelled."))
                });
            if !replaced {
                self.push_display_message(DisplayMessage::system("Login cancelled.".to_string()));
            }
            self.set_status_notice("Login cancelled");
            return;
        }

        if trimmed.is_empty()
            && !matches!(
                &pending,
                PendingLogin::ApiKeyProfile {
                    api_key_optional: true,
                    ..
                }
            )
        {
            let help = match &pending {
                PendingLogin::AutoImportSelection { .. } => {
                    "Auto import is waiting for your selection. Reply with a to approve all, 1,3 to approve specific sources, or /cancel to abort.".to_string()
                }
                PendingLogin::AutoApiKey => {
                    "Paste an API key below, or type /cancel to abort.".to_string()
                }
                PendingLogin::ApiKeyChooseProvider { .. } => {
                    "Reply with a provider number or name (for example: openai-api, deepseek, mistral), or /cancel.".to_string()
                }
                PendingLogin::ApiKeyProfile { .. } | PendingLogin::CursorApiKey => {
                    "Paste your API key below, or type /cancel to abort.".to_string()
                }
                _ => "Login still in progress. Complete it in your browser, or paste the callback URL / authorization code here. Type /cancel to abort.".to_string(),
            };
            self.push_display_message(DisplayMessage::system(help));
            self.pending_login = Some(pending);
            return;
        }

        match &pending {
            PendingLogin::OpenAiAccount { .. } if !looks_like_oauth_callback_input(trimmed) => {
                self.push_display_message(DisplayMessage::system(
                    "Still waiting for the browser callback. Paste the full callback URL or query string if you want to finish manually, or keep waiting for the automatic redirect.".to_string(),
                ));
                self.pending_login = Some(pending);
                return;
            }
            PendingLogin::Antigravity { .. } if !looks_like_oauth_callback_input(trimmed) => {
                self.push_display_message(DisplayMessage::system(
                    "Still waiting for the browser callback. Paste the full callback URL or query string if you want to finish manually, or keep waiting for the automatic redirect.".to_string(),
                ));
                self.pending_login = Some(pending);
                return;
            }
            _ => {}
        }

        match pending {
            PendingLogin::Exchanging { provider } => {
                self.set_status_notice("Login only: exchanging credentials, input not sent to AI");
                self.pending_login = Some(PendingLogin::Exchanging { provider });
            }
            PendingLogin::Remote => {
                // SSH input must never fall through to laptop credential handlers.
                self.append_ssh_login_input(&input);
            }
            PendingLogin::ClaudeAccount {
                verifier,
                label,
                redirect_uri,
            } => {
                self.pending_login = Some(PendingLogin::Exchanging {
                    provider: "claude".to_string(),
                });
                self.set_status_notice(format!("Login [{}]: exchanging...", label));
                let input_owned = input.clone();
                let label_clone = label.clone();
                tokio::spawn(async move {
                    match Self::claude_token_exchange(
                        verifier,
                        input_owned,
                        &label_clone,
                        redirect_uri,
                    )
                    .await
                    {
                        Ok(msg) => {
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: "claude".to_string(),
                                success: true,
                                message: msg,
                            }));
                        }
                        Err(e) => {
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: "claude".to_string(),
                                success: false,
                                message: format!("Claude login [{}] failed: {}", label_clone, e),
                            }));
                        }
                    }
                });
                self.update_login_progress_exchange(
                    auth_progress::CLAUDE_LOGIN_TITLE,
                    Some(&label),
                );
            }
            PendingLogin::OpenAiAccount {
                verifier,
                label,
                expected_state,
                redirect_uri,
                device_fallback_cancelled,
            } => {
                if let Some(cancelled) = device_fallback_cancelled {
                    cancelled.store(true, std::sync::atomic::Ordering::Release);
                }
                self.pending_login = Some(PendingLogin::Exchanging {
                    provider: "openai".to_string(),
                });
                self.set_status_notice(format!("Login [{}]: exchanging...", label));
                let input_owned = input.clone();
                let label_clone = label.clone();
                tokio::spawn(async move {
                    match Self::openai_token_exchange(
                        verifier,
                        input_owned,
                        Some(label_clone.clone()),
                        Some(expected_state),
                        &redirect_uri,
                    )
                    .await
                    {
                        Ok(msg) => {
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: "openai".to_string(),
                                success: true,
                                message: msg,
                            }));
                        }
                        Err(e) => {
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: "openai".to_string(),
                                success: false,
                                message: format!("OpenAI login [{}] failed: {}", label_clone, e),
                            }));
                        }
                    }
                });
                self.update_openai_login_exchange(&label);
            }
            PendingLogin::Gemini {
                verifier,
                expected_state,
                redirect_uri,
            } => {
                self.pending_login = Some(PendingLogin::Exchanging {
                    provider: "gemini".to_string(),
                });
                self.set_status_notice("Login: exchanging...");
                let input_owned = input.clone();
                tokio::spawn(async move {
                    match crate::auth::gemini::exchange_callback_input(
                        &verifier,
                        input_owned.trim(),
                        expected_state.as_deref(),
                        &redirect_uri,
                    )
                    .await
                    {
                        Ok(tokens) => {
                            let msg = if let Some(email) = tokens.email {
                                format!("Successfully logged in to Gemini! (account: {})", email)
                            } else {
                                "Successfully logged in to Gemini!".to_string()
                            };
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: "gemini".to_string(),
                                success: true,
                                message: msg,
                            }));
                        }
                        Err(e) => {
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: "gemini".to_string(),
                                success: false,
                                message: format!("Gemini login failed: {}", e),
                            }));
                        }
                    }
                });
                self.update_login_progress_exchange(auth_progress::GEMINI_LOGIN_TITLE, None);
            }
            PendingLogin::AntigravityCli { input: code_tx } => {
                self.pending_login = Some(PendingLogin::Exchanging {
                    provider: "antigravity".to_string(),
                });
                self.set_status_notice("Login: exchanging...");
                if code_tx.send(input.trim().to_string()).is_err() {
                    Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                        provider: "antigravity".to_string(),
                        success: false,
                        message: "Antigravity login failed: agy login process exited".to_string(),
                    }));
                }
                self.update_login_progress_exchange(auth_progress::ANTIGRAVITY_LOGIN_TITLE, None);
            }
            PendingLogin::Antigravity {
                verifier,
                expected_state,
                redirect_uri,
            } => {
                self.pending_login = Some(PendingLogin::Exchanging {
                    provider: "antigravity".to_string(),
                });
                self.set_status_notice("Login: exchanging...");
                let input_owned = input.clone();
                tokio::spawn(async move {
                    match Self::antigravity_token_exchange(
                        verifier,
                        input_owned,
                        Some(expected_state),
                        redirect_uri,
                    )
                    .await
                    {
                        Ok(msg) => {
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: "antigravity".to_string(),
                                success: true,
                                message: msg,
                            }));
                        }
                        Err(e) => {
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: "antigravity".to_string(),
                                success: false,
                                message: format!("Antigravity login failed: {}", e),
                            }));
                        }
                    }
                });
                self.update_login_progress_exchange(auth_progress::ANTIGRAVITY_LOGIN_TITLE, None);
            }
            PendingLogin::AutoApiKey => {
                let key = crate::provider_catalog::normalize_pasted_api_key(&input);
                if key.is_empty() {
                    self.push_display_message(DisplayMessage::error(
                        "API key cannot be empty.".to_string(),
                    ));
                    self.pending_login = Some(PendingLogin::AutoApiKey);
                    return;
                }
                if key.len() < 8 && key.chars().all(|c| c.is_ascii_digit()) {
                    self.push_display_message(DisplayMessage::error(format!(
                        "'{}' looks like a menu selection, not an API key. Paste the API key itself, or /cancel.",
                        key
                    )));
                    self.pending_login = Some(PendingLogin::AutoApiKey);
                    return;
                }
                match crate::provider_catalog::detect_api_key_provider(&key) {
                    crate::provider_catalog::ApiKeyDetection::Matched(provider) => {
                        self.validate_and_save_detected_api_key(provider, key, true);
                    }
                    crate::provider_catalog::ApiKeyDetection::Ambiguous { prefix, candidates } => {
                        let choices =
                            crate::provider_catalog::format_api_key_candidates(candidates);
                        self.push_display_message(DisplayMessage::system(format!(
                            "Keys starting with `{prefix}` are used by multiple providers:\n{choices}\n\nReply with a number or any provider name, or /cancel."
                        )));
                        self.set_status_notice("Login: pick provider for key...");
                        self.pending_login =
                            Some(PendingLogin::ApiKeyChooseProvider { key, candidates });
                    }
                    crate::provider_catalog::ApiKeyDetection::Unknown => {
                        self.push_display_message(DisplayMessage::system(
                            "Couldn't detect the provider from that key automatically.\nReply with the provider name (e.g. mistral, deepseek, openrouter, cerebras, bedrock), or /cancel."
                                .to_string(),
                        ));
                        self.set_status_notice("Login: enter provider name...");
                        self.pending_login = Some(PendingLogin::ApiKeyChooseProvider {
                            key,
                            candidates: &[],
                        });
                    }
                }
            }
            PendingLogin::ApiKeyChooseProvider { key, candidates } => {
                match crate::provider_catalog::resolve_api_key_provider_input(trimmed, candidates) {
                    Some(provider) => {
                        self.validate_and_save_detected_api_key(provider, key, false);
                    }
                    None => {
                        let hint = if candidates.is_empty() {
                            "Enter an API-key provider name (e.g. openai-api, anthropic-api, deepseek, mistral, openrouter), or /cancel.".to_string()
                        } else {
                            format!(
                                "Enter 1-{} or a provider name ({}), or /cancel.",
                                candidates.len(),
                                crate::provider_catalog::format_api_key_candidates(candidates)
                            )
                        };
                        self.push_display_message(DisplayMessage::error(format!(
                            "Unknown API-key provider '{trimmed}'. {hint}"
                        )));
                        self.pending_login =
                            Some(PendingLogin::ApiKeyChooseProvider { key, candidates });
                    }
                }
            }
            PendingLogin::ApiKeyProfile {
                provider_id,
                provider,
                auth_method,
                docs_url,
                env_file,
                key_name,
                default_model,
                endpoint,
                api_key_optional,
                openai_compatible_profile,
            } => {
                let key = crate::provider_catalog::normalize_pasted_api_key(&input);
                if key.is_empty() && !api_key_optional {
                    self.push_display_message(DisplayMessage::error(
                        "API key cannot be empty.".to_string(),
                    ));
                    self.pending_login = Some(PendingLogin::ApiKeyProfile {
                        provider_id,
                        provider,
                        auth_method,
                        docs_url,
                        env_file,
                        key_name,
                        default_model,
                        endpoint,
                        api_key_optional,
                        openai_compatible_profile,
                    });
                    return;
                }
                // Real API keys are never short digit strings. Users sometimes
                // type a menu number like `1` here, trying to select from a
                // numbered list shown earlier; silently saving that as the key
                // bricks the provider until they log in again (issue #496).
                if !key.is_empty() && key.len() < 8 && key.chars().all(|c| c.is_ascii_digit()) {
                    self.push_display_message(DisplayMessage::error(format!(
                        "'{}' looks like a menu selection, not an API key. This prompt is waiting for the {} API key itself. Paste the key (see {}), or type /cancel to abort.",
                        key, provider, docs_url
                    )));
                    self.pending_login = Some(PendingLogin::ApiKeyProfile {
                        provider_id,
                        provider,
                        auth_method,
                        docs_url,
                        env_file,
                        key_name,
                        default_model,
                        endpoint,
                        api_key_optional,
                        openai_compatible_profile,
                    });
                    return;
                }
                if key_name == "OPENROUTER_API_KEY" && !key.starts_with("sk-or-") {
                    self.push_display_message(DisplayMessage::system(
                        "OpenRouter keys typically start with sk-or-. Saving anyway...".to_string(),
                    ));
                }

                let resolved_openai_compatible = openai_compatible_profile
                    .map(crate::provider_catalog::resolve_openai_compatible_profile);

                // Record the key-save attempt before touching disk. This is the
                // single most important breadcrumb for issue #312 ("paste API
                // key for OpenAI-compatible/opencode silently returns to menu"):
                // it proves the input was received and which env var/file jcode
                // tried to write, without logging the key itself.
                crate::logging::event_info(
                    "login_api_key_save_attempt",
                    vec![
                        ("provider_id", provider_id.clone()),
                        ("provider", provider.clone()),
                        ("auth_method", auth_method.clone()),
                        ("env_var", key_name.clone()),
                        ("env_file", env_file.clone()),
                        ("input_len", key.len().to_string()),
                        ("optional", api_key_optional.to_string()),
                        (
                            "openai_compatible",
                            openai_compatible_profile.is_some().to_string(),
                        ),
                    ],
                );

                let save_result: anyhow::Result<()> = if let Some(resolved) =
                    resolved_openai_compatible.as_ref()
                {
                    (|| {
                        if resolved.requires_api_key {
                            crate::provider_catalog::save_env_value_to_env_file(
                                crate::provider_catalog::OPENAI_COMPAT_LOCAL_ENABLED_ENV,
                                &resolved.env_file,
                                None,
                            )?;
                            crate::provider_catalog::save_named_api_key(
                                &resolved.env_file,
                                &resolved.api_key_env,
                                key.trim(),
                            )
                        } else {
                            crate::provider_catalog::save_env_value_to_env_file(
                                crate::provider_catalog::OPENAI_COMPAT_LOCAL_ENABLED_ENV,
                                &resolved.env_file,
                                Some("1"),
                            )?;
                            if key.trim().is_empty() {
                                crate::provider_catalog::save_env_value_to_env_file(
                                    &resolved.api_key_env,
                                    &resolved.env_file,
                                    None,
                                )
                            } else {
                                crate::provider_catalog::save_named_api_key(
                                    &resolved.env_file,
                                    &resolved.api_key_env,
                                    key.trim(),
                                )
                            }
                        }
                    })()
                } else if key_name == crate::subscription_catalog::JCODE_API_KEY_ENV {
                    (|| {
                        let mut content = format!("{}={}\n", key_name, key);
                        if let Some(base) = crate::subscription_catalog::configured_api_base() {
                            content.push_str(&format!(
                                "{}={}\n",
                                crate::subscription_catalog::JCODE_API_BASE_ENV,
                                base
                            ));
                        }

                        let config_dir = crate::storage::app_config_dir()?;
                        std::fs::create_dir_all(&config_dir)?;
                        crate::platform::set_directory_permissions_owner_only(&config_dir)?;

                        let file_path = config_dir.join(&env_file);
                        std::fs::write(&file_path, content)?;
                        crate::platform::set_permissions_owner_only(&file_path)?;
                        Ok(())
                    })()
                } else if key_name == crate::provider::bedrock::API_KEY_ENV {
                    (|| {
                        crate::provider_catalog::save_named_api_key(&env_file, &key_name, &key)?;
                        crate::provider_catalog::save_env_value_to_env_file(
                            crate::provider::bedrock::REGION_ENV,
                            &env_file,
                            Some("us-east-2"),
                        )
                    })()
                } else {
                    crate::provider_catalog::save_named_api_key(&env_file, &key_name, &key)
                };

                match save_result {
                    Ok(()) => {
                        crate::auth::AuthStatus::invalidate_cache();
                        crate::logging::event_info(
                            "login_api_key_saved",
                            vec![
                                ("provider_id", provider_id.clone()),
                                ("provider", provider.clone()),
                                ("env_var", key_name.clone()),
                                ("env_file", env_file.clone()),
                                (
                                    "openai_compatible",
                                    openai_compatible_profile.is_some().to_string(),
                                ),
                            ],
                        );
                        if key_name == crate::provider::bedrock::API_KEY_ENV {
                            crate::provider::activation::select_initial_runtime_provider_key(
                                "bedrock",
                            );
                            if let Some(default_model) = default_model.as_deref() {
                                crate::env::set_var("JCODE_BEDROCK_MODEL", default_model);
                            }
                        }

                        if let Some(profile) = openai_compatible_profile {
                            crate::provider_catalog::apply_openai_compatible_profile_env(Some(
                                profile,
                            ));
                            self.start_openai_compatible_post_login_activation(
                                profile.id.to_string(),
                                provider.clone(),
                            );
                        }

                        let effective_default_model = resolved_openai_compatible
                            .as_ref()
                            .and_then(|resolved| resolved.default_model.as_deref())
                            .or(default_model.as_deref());
                        let model_hint = effective_default_model
                            .map(|m| format!("\nSuggested default model: {}", m))
                            .unwrap_or_default();
                        let guidance = if key_name == crate::subscription_catalog::JCODE_API_KEY_ENV
                        {
                            format!(
                                "Use /login jcode to access curated models via your router. If the model list looks stale, run /refresh-model-list.\nDocs: {}",
                                docs_url
                            )
                        } else if let Some(resolved) = resolved_openai_compatible.as_ref() {
                            if resolved.requires_api_key {
                                "Fetching models now. Jcode will switch to an accessible model returned by the live catalog and show the catalog diff when discovery finishes. If the model list looks stale, run /refresh-model-list.".to_string()
                            } else {
                                format!(
                                    "Local endpoint configured at {}. Fetching models now; Jcode will switch to an accessible model returned by the live catalog and show the catalog diff when discovery finishes. If the model list looks stale, run /refresh-model-list.",
                                    endpoint.as_deref().unwrap_or(resolved.api_base.as_str()),
                                )
                            }
                        } else if key_name == crate::provider::bedrock::API_KEY_ENV {
                            "You can now use /model to switch to Bedrock models. TUI onboarding saved region us-east-2; for a different region, run jcode login --provider bedrock from a terminal.".to_string()
                        } else if key_name == "OPENROUTER_API_KEY" {
                            "Refreshing models automatically. Use /model to switch to OpenRouter models.".to_string()
                        } else {
                            "Refreshing models automatically. Use /model to pick a model."
                                .to_string()
                        };
                        let saved_label =
                            if let Some(resolved) = resolved_openai_compatible.as_ref() {
                                if resolved.requires_api_key {
                                    format!("✓ {} API key saved", provider)
                                } else if key.trim().is_empty() {
                                    format!("✓ {} local endpoint saved", provider)
                                } else {
                                    format!("✓ {} local endpoint and API key saved", provider)
                                }
                            } else {
                                format!("✓ {} API key saved", provider)
                            };
                        Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                            provider: provider.clone(),
                            success: true,
                            message: format!("{}.\n{}{}", saved_label, guidance, model_hint),
                        }));
                    }
                    Err(e) => {
                        let reason = crate::auth::login_diagnostics::classify_auth_failure_message(
                            &e.to_string(),
                        );
                        crate::logging::event_error(
                            "login_api_key_save_failed",
                            vec![
                                ("provider_id", provider_id.clone()),
                                ("provider", provider.clone()),
                                ("env_var", key_name.clone()),
                                ("env_file", env_file.clone()),
                                ("reason", reason.label().to_string()),
                                ("error", e.to_string()),
                            ],
                        );
                        crate::telemetry::record_auth_failed_reason(
                            &provider_id,
                            &auth_method,
                            reason.label(),
                        );
                        self.push_display_message(DisplayMessage::error(format!(
                            "Failed to save {} key: {}",
                            provider, e
                        )));
                        self.pending_login = Some(PendingLogin::ApiKeyProfile {
                            provider_id,
                            provider,
                            auth_method,
                            docs_url,
                            env_file,
                            key_name,
                            default_model,
                            endpoint,
                            api_key_optional,
                            openai_compatible_profile,
                        });
                    }
                }
            }
            PendingLogin::OpenAiCompatibleApiBase { profile } => {
                let api_base = input.trim();
                if !api_base.is_empty() {
                    let normalized = match crate::provider_catalog::normalize_api_base(api_base) {
                        Some(value) => value,
                        None => {
                            self.push_display_message(DisplayMessage::error(
                                "OpenAI-compatible API base must be https://..., or http:// with a localhost/.local name or a bare IP address."
                                    .to_string(),
                            ));
                            self.pending_login =
                                Some(PendingLogin::OpenAiCompatibleApiBase { profile });
                            return;
                        }
                    };
                    if let Err(err) = crate::provider_catalog::save_env_value_to_env_file(
                        "JCODE_OPENAI_COMPAT_API_BASE",
                        crate::provider_catalog::OPENAI_COMPAT_PROFILE.env_file,
                        Some(&normalized),
                    ) {
                        self.push_display_message(DisplayMessage::error(format!(
                            "Failed to save OpenAI-compatible API base: {}",
                            err
                        )));
                        self.pending_login =
                            Some(PendingLogin::OpenAiCompatibleApiBase { profile });
                        return;
                    }
                }
                self.start_openai_compatible_key_login(profile);
            }
            PendingLogin::AzureEndpoint => {
                let endpoint_raw = input.trim();
                let Some(endpoint) = crate::auth::azure::normalize_endpoint(endpoint_raw) else {
                    self.push_display_message(DisplayMessage::error(
                        "Invalid Azure OpenAI endpoint. Use https://<resource>.openai.azure.com or the full /openai/v1 URL."
                            .to_string(),
                    ));
                    self.pending_login = Some(PendingLogin::AzureEndpoint);
                    return;
                };
                self.push_display_message(DisplayMessage::system(
                    "Azure endpoint accepted. Now enter the Azure deployment/model name, for example gpt-4.1-nano."
                        .to_string(),
                ));
                self.set_status_notice("Login: Azure model...");
                self.pending_login = Some(PendingLogin::AzureModel { endpoint });
            }
            PendingLogin::AzureModel { endpoint } => {
                let model = input.trim().to_string();
                if model.is_empty() {
                    self.push_display_message(DisplayMessage::error(
                        "Azure deployment/model name cannot be empty.".to_string(),
                    ));
                    self.pending_login = Some(PendingLogin::AzureModel { endpoint });
                    return;
                }
                self.push_display_message(DisplayMessage::system(
                    "Authentication method:\n\n\
                     1 Microsoft Entra ID via DefaultAzureCredential, for example az login\n\
                     2 Azure OpenAI API key\n\n\
                     Enter 1 or 2 [1]."
                        .to_string(),
                ));
                self.set_status_notice("Login: Azure auth method...");
                self.pending_login = Some(PendingLogin::AzureAuthChoice { endpoint, model });
            }
            PendingLogin::AzureAuthChoice { endpoint, model } => {
                let choice = input.trim();
                let use_entra = match choice {
                    "" | "1" => true,
                    "2" => false,
                    other
                        if other.eq_ignore_ascii_case("entra")
                            || other.eq_ignore_ascii_case("oauth") =>
                    {
                        true
                    }
                    other
                        if other.eq_ignore_ascii_case("key")
                            || other.eq_ignore_ascii_case("api-key") =>
                    {
                        false
                    }
                    _ => {
                        self.push_display_message(DisplayMessage::error(
                            "Invalid auth choice. Enter 1 for Entra ID or 2 for API key."
                                .to_string(),
                        ));
                        self.pending_login =
                            Some(PendingLogin::AzureAuthChoice { endpoint, model });
                        return;
                    }
                };
                if use_entra {
                    match Self::save_azure_config(&endpoint, &model, true, None) {
                        Ok(()) => self.finish_azure_login(true),
                        Err(err) => {
                            self.push_display_message(DisplayMessage::error(format!(
                                "Failed to save Azure OpenAI configuration: {}",
                                err
                            )));
                            self.pending_login =
                                Some(PendingLogin::AzureAuthChoice { endpoint, model });
                        }
                    }
                } else {
                    self.push_display_message(DisplayMessage::system(
                        "Paste your Azure OpenAI API key, or type /cancel to abort.".to_string(),
                    ));
                    self.set_status_notice("Login: Azure API key...");
                    self.pending_login = Some(PendingLogin::AzureApiKey { endpoint, model });
                }
            }
            PendingLogin::AzureApiKey { endpoint, model } => {
                let key = input.trim().to_string();
                if key.is_empty() {
                    self.push_display_message(DisplayMessage::error(
                        "Azure OpenAI API key cannot be empty.".to_string(),
                    ));
                    self.pending_login = Some(PendingLogin::AzureApiKey { endpoint, model });
                    return;
                }
                match Self::save_azure_config(&endpoint, &model, false, Some(&key)) {
                    Ok(()) => self.finish_azure_login(false),
                    Err(err) => {
                        self.push_display_message(DisplayMessage::error(format!(
                            "Failed to save Azure OpenAI configuration: {}",
                            err
                        )));
                        self.pending_login = Some(PendingLogin::AzureApiKey { endpoint, model });
                    }
                }
            }
            PendingLogin::CursorApiKey => {
                let key = input.trim().to_string();
                if key.is_empty() {
                    self.push_display_message(DisplayMessage::error(
                        "API key cannot be empty.".to_string(),
                    ));
                    self.pending_login = Some(PendingLogin::CursorApiKey);
                    return;
                }

                match crate::auth::cursor::save_api_key(&key) {
                    Ok(()) => {
                        crate::auth::AuthStatus::invalidate_cache();
                        Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                            provider: "cursor".to_string(),
                            success: true,
                            message: format!(
                                "Cursor API key saved.\n\n\
                                 Stored at {}.\n\
                                 jcode will use it with the native Cursor HTTPS transport.",
                                crate::storage::app_config_dir()
                                    .expect("config directory resolved while saving Cursor API key")
                                    .join("cursor.env")
                                    .display()
                            ),
                        }));
                    }
                    Err(e) => {
                        let reason = crate::auth::login_diagnostics::classify_auth_failure_message(
                            &e.to_string(),
                        );
                        crate::telemetry::record_auth_failed_reason(
                            "cursor",
                            "api_key",
                            reason.label(),
                        );
                        self.push_display_message(DisplayMessage::error(format!(
                            "Failed to save Cursor API key: {}",
                            e
                        )));
                        self.pending_login = Some(PendingLogin::CursorApiKey);
                    }
                }
            }
            PendingLogin::Copilot => {
                self.push_display_message(DisplayMessage::system(
                    "Copilot login is waiting for browser authorization.\n\
                     Complete the login in your browser, or type /cancel to abort."
                        .to_string(),
                ));
                self.pending_login = Some(PendingLogin::Copilot);
            }
            PendingLogin::MuseSubscription { .. } => {
                self.push_display_message(DisplayMessage::system(
                    "Muse subscription login is waiting for browser authorization.\n\
                     Complete the login in your browser, or type /cancel to abort."
                        .to_string(),
                ));
                self.pending_login = Some(pending);
            }
            PendingLogin::GrokBuild => {
                self.push_display_message(DisplayMessage::system(
                    "Grok Build login is waiting for browser authorization. Complete the xAI login in your browser, or type /cancel to dismiss."
                        .to_string(),
                ));
                self.pending_login = Some(PendingLogin::GrokBuild);
            }
            PendingLogin::AutoImportSelection { candidates } => {
                let selected = match crate::external_auth::parse_external_auth_review_selection(
                    &input,
                    candidates.len(),
                ) {
                    Ok(selected) => selected,
                    Err(err) => {
                        self.push_display_message(DisplayMessage::error(err.to_string()));
                        self.pending_login = Some(PendingLogin::AutoImportSelection { candidates });
                        return;
                    }
                };

                if selected.is_empty() {
                    self.push_display_message(DisplayMessage::system(
                        "Skipped external login import. Run `/login` anytime to choose a provider."
                            .to_string(),
                    ));
                    self.set_status_notice("Login: auto import skipped");
                    return;
                }

                self.set_status_notice("Login: importing approved sources...");
                tokio::spawn(async move {
                    match crate::external_auth::run_external_auth_auto_import_candidates(
                        &candidates,
                        &selected,
                    )
                    .await
                    {
                        Ok(outcome) => {
                            // Auto-import bypasses the manual `pending_login`
                            // telemetry path, so record `auth_success` for each
                            // imported provider to keep the activation funnel
                            // accurate.
                            for (provider, method) in &outcome.imported_auth_labels {
                                crate::telemetry::record_auth_success(provider, method);
                            }
                            let imported_provider = if outcome.imported > 0 {
                                crate::auth::lifecycle::preferred_frontier_auth_provider(
                                    &crate::auth::AuthStatus::check_fast(),
                                )
                                .or_else(|| outcome.preferred_activation_provider())
                                .unwrap_or("auto-import")
                                .to_string()
                            } else {
                                "auto-import".to_string()
                            };
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: imported_provider,
                                success: outcome.imported > 0,
                                message: outcome.render_markdown(),
                            }));
                        }
                        Err(err) => {
                            Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                                provider: "auto-import".to_string(),
                                success: false,
                                message: format!("Auto import failed: {}", err),
                            }));
                        }
                    }
                });
            }
        }
    }

    pub(super) fn onboarding_should_prefer_strongest_model(&self) -> bool {
        if !self.onboarding_flow_active() {
            return false;
        }

        let provider_config = &crate::config::config().provider;
        let has_explicit_default = provider_config
            .default_provider
            .as_deref()
            .is_some_and(|provider| !provider.trim().is_empty())
            || provider_config
                .default_model
                .as_deref()
                .is_some_and(|model| !model.trim().is_empty());
        let runtime_provider_explicit = std::env::var("JCODE_INITIAL_PROVIDER_EXPLICIT")
            .ok()
            .is_some_and(|value| {
                let value = value.trim().to_ascii_lowercase();
                matches!(value.as_str(), "1" | "true" | "yes" | "on")
            });

        !has_explicit_default && !runtime_provider_explicit
    }

    fn trigger_provider_auth_changed(
        &mut self,
        provider_hint: Option<&str>,
        prefer_strongest: bool,
        select_local_model: bool,
    ) {
        crate::logging::auth_event(
            "auth_changed_triggered",
            self.provider.name(),
            &[("surface", "tui")],
        );
        crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(
            crate::bus::UiActivity::auth(
                Some(self.session.id.clone()),
                "",
                Some("Auth: refreshing model routes..."),
            ),
        ));
        // Remote mode forwards the auth change to the server immediately after
        // this handler returns. Refreshing the client-side provider as well used
        // to duplicate every catalog network request and could race the first
        // onboarding prompt with a second model switch.
        if self.is_remote {
            return;
        }
        let provider = Arc::clone(&self.provider);
        let provider_hint = provider_hint.map(str::to_string);
        let session_id = self.session.id.clone();
        let auto_selection_active = Arc::clone(&self.onboarding_auto_model_selection_active);
        let auto_selection_baseline = Arc::clone(&self.onboarding_auto_model_selection_baseline);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let activation = crate::auth::lifecycle::activate_auth_change(
                    &crate::auth::lifecycle::AuthActivationRequest::new(provider_hint, None),
                );
                provider.on_auth_changed();
                if select_local_model && activation.provider_id.is_some() {
                    let model_before_catalog_wait = provider.model();
                    // Select from hot/local routes once. Live catalogs publish
                    // ModelsUpdated and are handled by the UI without holding the
                    // login flow in a polling loop.
                    'select_local: {
                        let routes = provider.model_routes();
                        let selection = if prefer_strongest {
                            if !auto_selection_active.load(std::sync::atomic::Ordering::Acquire)
                                || provider.model() != model_before_catalog_wait
                            {
                                break 'select_local;
                            }
                            let Some(route) =
                                crate::auth::lifecycle::globally_preferred_default_route(&routes)
                            else {
                                break 'select_local;
                            };
                            let exact_route = crate::provider::RouteSelection::from_model_route(&route);
                            let default_selection =
                                crate::provider::MultiProvider::default_model_selection_from_route(
                                    &route.model,
                                    &route.api_method,
                                    &route.provider,
                                );
                            Some((
                                route.model,
                                exact_route.routed_model_spec(),
                                default_selection.provider_key,
                                Some(exact_route),
                            ))
                        } else {
                            let current_model = provider.model();
                            crate::auth::lifecycle::provider_model_to_select_after_auth_with_configured_default(
                                &activation,
                                crate::config::config().provider.default_model.as_deref(),
                                Some(&current_model),
                                &routes,
                            )
                            .map(|model| {
                                let model_request =
                                    activation.model_switch_request(provider.name(), &model);
                                let provider_key = crate::provider::MultiProvider::session_provider_key_for_model_request(
                                    &model_request,
                                    provider.name(),
                                );
                                (model, model_request, provider_key, None)
                            })
                        };
                        let Some((model, model_request, provider_key, exact_route)) = selection else {
                            break 'select_local;
                        };
                        if prefer_strongest
                            && (!auto_selection_active
                                .load(std::sync::atomic::Ordering::Acquire)
                                || provider.model() != model_before_catalog_wait)
                        {
                            break 'select_local;
                        }
                        let applied = exact_route.as_ref().map_or_else(
                            || provider.set_model(&model_request),
                            |selection| provider.set_route_selection(selection),
                        );
                        if applied.is_ok() {
                            *auto_selection_baseline
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                Some(provider.model());
                            crate::bus::Bus::global().publish_models_updated();
                            crate::bus::Bus::global().publish(
                                crate::bus::BusEvent::ProviderModelActivated {
                                    session_id: session_id.clone(),
                                    model: model.clone(),
                                    provider_key,
                                    message: format!(
                                        "Login ready. Switched to the strongest available default model: {model}."
                                    ),
                                    open_picker: false,
                                },
                            );
                        }
                    }
                }
                // Hot provider initialization is complete even if live catalog
                // prefetches are still running. Wake the picker now so it can use
                // the newly available routes instead of the pre-login snapshot.
                crate::bus::Bus::global().publish(crate::bus::BusEvent::AuthCatalogRefreshReady);
            });
        } else {
            let activation = crate::auth::lifecycle::activate_auth_change(
                &crate::auth::lifecycle::AuthActivationRequest::new(provider_hint, None),
            );
            provider.on_auth_changed();
            if select_local_model && activation.provider_id.is_some() {
                let routes = provider.model_routes();
                if prefer_strongest {
                    if let Some(route) =
                        crate::auth::lifecycle::globally_preferred_default_route(&routes)
                    {
                        let selection = crate::provider::RouteSelection::from_model_route(&route);
                        let model_request = selection.routed_model_spec();
                        if provider.set_route_selection(&selection).is_ok() {
                            self.finalize_model_switch(&model_request);
                        }
                    }
                } else {
                    let current_model = provider.model();
                    if let Some(model) = crate::auth::lifecycle::provider_model_to_select_after_auth_with_configured_default(
                        &activation,
                        crate::config::config().provider.default_model.as_deref(),
                        Some(&current_model),
                        &routes,
                    ) {
                        let model_request =
                            activation.model_switch_request(provider.name(), &model);
                        if provider.set_model(&model_request).is_ok() {
                            self.finalize_model_switch(&model_request);
                        }
                    }
                }
            }
            self.finish_auth_catalog_refresh();
        }
    }

    /// Adopt a better route delivered by a background catalog refresh, but
    /// never override a model the user selected after onboarding began.
    pub(super) fn maybe_apply_event_driven_onboarding_model(&mut self) {
        if !self
            .onboarding_auto_model_selection_active
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        let baseline = self
            .onboarding_auto_model_selection_baseline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if baseline.as_deref() != Some(self.provider.model().as_str()) {
            self.onboarding_auto_model_selection_active
                .store(false, std::sync::atomic::Ordering::Release);
            return;
        }
        let routes = self.provider.model_routes();
        let Some(route) = crate::auth::lifecycle::globally_preferred_default_route(&routes) else {
            return;
        };
        let selection = crate::provider::RouteSelection::from_model_route(&route);
        let model_request = selection.routed_model_spec();
        if self.provider.set_route_selection(&selection).is_err() {
            return;
        }
        let model = self.finalize_model_switch(&model_request);
        *self
            .onboarding_auto_model_selection_baseline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(model);
    }

    fn login_provider_is_azure(provider: &str) -> bool {
        let provider = provider.trim();
        provider.eq_ignore_ascii_case("azure")
            || provider.eq_ignore_ascii_case("azure-openai")
            || provider.eq_ignore_ascii_case("azure openai")
    }

    fn activate_azure_runtime_model_after_login(&mut self) {
        let activated_model = match crate::provider::activation::apply_azure_openai_runtime() {
            Ok(model) => model,
            Err(error) => {
                let message = error.to_string();
                crate::logging::auth_event(
                    "auth_changed_runtime_activation_failed",
                    "azure-openai",
                    &[("surface", "tui"), ("reason", message.as_str())],
                );
                self.trigger_provider_auth_changed(Some("azure-openai"), false, true);
                return;
            }
        };

        // Rebuild the OpenAI-compatible transport under the Azure runtime before
        // selecting the configured deployment. This is local-only state; it does
        // not send a prompt or resume an upstream conversation.
        self.provider.on_auth_changed();

        let Some(model) = activated_model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
        else {
            crate::bus::Bus::global().publish_models_updated();
            return;
        };

        let model_request = if self.provider.name().eq_ignore_ascii_case("openrouter") {
            model.to_string()
        } else {
            format!("openrouter:{}", model)
        };

        match self.provider.set_model(&model_request) {
            Ok(()) => {
                let active_model = self.finalize_model_switch(&model_request);
                crate::bus::Bus::global().publish_models_updated();
                crate::logging::auth_event(
                    "auth_changed_runtime_model_applied",
                    "azure-openai",
                    &[("surface", "tui"), ("provider_session", "reset")],
                );
                self.set_status_notice(format!("Login: Azure OpenAI ready ({})", active_model));
            }
            Err(error) => {
                let message = error.to_string();
                crate::logging::auth_event(
                    "auth_changed_runtime_model_failed",
                    "azure-openai",
                    &[("surface", "tui"), ("reason", message.as_str())],
                );
                crate::bus::Bus::global().publish_models_updated();
            }
        }
    }

    pub(super) fn start_openai_compatible_post_login_activation(
        &mut self,
        provider_id: String,
        provider_label: String,
    ) {
        crate::logging::event_info(
            "login_post_activation_started",
            vec![
                ("provider_id", provider_id.clone()),
                ("provider", provider_label.clone()),
                ("session_id", self.session.id.clone()),
            ],
        );
        crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(
            crate::bus::UiActivity::catalog(
                Some(self.session.id.clone()),
                format!(
                    "{} Model Discovery Started\n\nSaved credentials are active. Jcode is fetching the live model catalog, will only switch to a model returned by that catalog, and will show what changed when discovery finishes.",
                    provider_label
                ),
                Some(format!("{}: fetching models...", provider_label)),
            ),
        ));
        self.set_status_notice(format!("{}: fetching models...", provider_label));
        self.invalidate_model_picker_cache();

        // Make the newly saved OpenAI-compatible credentials usable in this
        // session immediately. The normal LoginCompleted path also calls this,
        // but doing it here lets the refresh task see the hot-added provider
        // without requiring a restart or a second user action.
        let provider = Arc::clone(&self.provider);
        let session_id = self.session.id.clone();
        let before_routes = provider.model_routes();
        self.provider.on_auth_changed();

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let result = provider.refresh_model_catalog().await;
                match result {
                    Ok(_summary) => {
                        let routes = provider.model_routes();
                        let expected_api_method = format!("openai-compatible:{}", provider_id);
                        let route_matches_profile = |route: &crate::provider::ModelRoute| {
                            route.available
                                && crate::provider::is_listable_model_name(&route.model)
                                && (route.api_method.eq_ignore_ascii_case(&expected_api_method)
                                    || route.api_method.eq_ignore_ascii_case(&provider_id))
                        };
                        let before_provider_routes = before_routes
                            .into_iter()
                            .filter(route_matches_profile)
                            .collect::<Vec<_>>();
                        let provider_routes = routes
                            .iter()
                            .filter(|route| route_matches_profile(route))
                            .cloned()
                            .collect::<Vec<_>>();
                        let before_provider_models = before_provider_routes
                            .iter()
                            .map(|route| route.model.clone())
                            .collect::<Vec<_>>();
                        let after_provider_models = provider_routes
                            .iter()
                            .map(|route| route.model.clone())
                            .collect::<Vec<_>>();
                        let summary = crate::provider::summarize_model_catalog_refresh(
                            before_provider_models,
                            after_provider_models,
                            before_provider_routes,
                            provider_routes.clone(),
                        );
                        let selected = provider_routes
                            .iter()
                            .find(|route| {
                                route.available
                                    && route.api_method.eq_ignore_ascii_case(&expected_api_method)
                                    && crate::provider::is_listable_model_name(&route.model)
                            })
                            .or_else(|| {
                                provider_routes.iter().find(|route| {
                                    route.available
                                        && route.api_method.eq_ignore_ascii_case(&provider_id)
                                        && crate::provider::is_listable_model_name(&route.model)
                                })
                            })
                            .map(|route| route.model.clone());

                        if let Some(model) = selected {
                            let model_request = format!("{}:{}", provider_id, model);
                            crate::logging::event_info(
                                "login_post_activation_route_selected",
                                vec![
                                    ("provider_id", provider_id.clone()),
                                    ("model", model.clone()),
                                    ("provider_routes", provider_routes.len().to_string()),
                                    ("models_added", summary.models_added.to_string()),
                                    ("routes_added", summary.routes_added.to_string()),
                                ],
                            );
                            match provider.set_model(&model_request) {
                                Ok(()) => {
                                    let provider_key = crate::provider::MultiProvider::session_provider_key_for_model_request(
                                        &model_request,
                                        provider.name(),
                                    );
                                    crate::logging::event_info(
                                        "login_post_activation_model_applied",
                                        vec![
                                            ("provider_id", provider_id.clone()),
                                            ("model", model.clone()),
                                            (
                                                "session_provider",
                                                provider_key.clone().unwrap_or_default(),
                                            ),
                                        ],
                                    );
                                    crate::bus::Bus::global().publish_models_updated();
                                    crate::bus::Bus::global().publish(
                                        crate::bus::BusEvent::ProviderModelActivated {
                                            session_id,
                                            model: model.clone(),
                                            provider_key,
                                            message: format!(
                                                "{} is ready.\n\nFetched model catalog: +{} models, +{} routes, ~{} changed.{}\n\nSwitched to {}. Use /model if you want to choose a different accessible model.\n\nIf the model list ever looks stale, run /refresh-model-list.",
                                                provider_label,
                                                summary.models_added,
                                                summary.routes_added,
                                                summary.routes_changed,
                                                {
                                                    let mut details = String::new();
                                                    super::model_context::append_model_name_diff(&mut details, &summary);
                                                    if details.is_empty() { String::new() } else { format!("\n{}", details) }
                                                },
                                                model
                                            ),
                                            open_picker: false,
                                        },
                                    );
                                }
                                Err(error) => {
                                    crate::logging::event_error(
                                        "login_post_activation_model_failed",
                                        vec![
                                            ("provider_id", provider_id.clone()),
                                            ("model", model.clone()),
                                            ("error", error.to_string()),
                                        ],
                                    );
                                    crate::bus::Bus::global().publish(
                                        crate::bus::BusEvent::LoginCompleted(
                                            crate::bus::LoginCompleted {
                                                provider: provider_label,
                                                success: false,
                                                message: format!(
                                                    "Fetched models, but failed to switch to {}: {}\n\nYou can run /refresh-model-list to retry model discovery.",
                                                    model, error
                                                ),
                                            },
                                        ),
                                    );
                                }
                            }
                        } else {
                            crate::logging::event_warn(
                                "login_post_activation_no_route",
                                vec![
                                    ("provider_id", provider_id.clone()),
                                    ("provider_routes", provider_routes.len().to_string()),
                                ],
                            );
                            crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(
                                crate::bus::UiActivity::catalog(
                                    Some(session_id),
                                    format!(
                                        "{} Model Discovery Still Updating\n\nSaved credentials are active, but this local refresh pass did not find a selectable {} route yet. Jcode is still processing the auth-change catalog refresh and will switch once provider routes are available. If the model list still looks stale after the auth catalog update, run /refresh-model-list.",
                                        provider_label, provider_label
                                    ),
                                    Some(format!(
                                        "{}: waiting for model routes...",
                                        provider_label
                                    )),
                                ),
                            ));
                        }
                    }
                    Err(error) => {
                        crate::logging::event_error(
                            "login_post_activation_refresh_failed",
                            vec![
                                ("provider_id", provider_id.clone()),
                                ("error", error.to_string()),
                            ],
                        );
                        crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(
                            crate::bus::UiActivity::catalog(
                                Some(session_id),
                                format!(
                                    "{} Model Discovery Still Updating\n\nSaved credentials are active, but this local refresh pass failed before the server auth-change catalog refresh finished. Jcode is still processing the auth-change catalog refresh and will switch once provider routes are available. If the model list still looks stale after the auth catalog update, run /refresh-model-list.\n\nLocal refresh error: {}",
                                    provider_label, error
                                ),
                                Some(format!(
                                    "{}: waiting for model routes...",
                                    provider_label
                                )),
                            ),
                        ));
                    }
                }
            });
        }
    }

    fn extract_device_code_from_message(message: &str) -> Option<&str> {
        message
            .split("Code: ")
            .nth(1)
            .or_else(|| message.split("Your code: ").nth(1))
            .and_then(|s| s.split_whitespace().next())
    }

    pub(super) fn handle_login_completed(&mut self, login: LoginCompleted) {
        if login.provider == "copilot_code" {
            if jcode_tui_messages::parse_collapsible_swarm_content(&login.message).is_some() {
                self.upsert_login_progress_card(
                    auth_progress::COPILOT_LOGIN_TITLE,
                    login.message.clone(),
                );
            } else {
                self.push_display_message(DisplayMessage::system(login.message.clone()));
            }
            if let Some(code) = Self::extract_device_code_from_message(&login.message) {
                self.set_status_notice(format!("Login: enter {} at GitHub", code));
            }
            return;
        }
        if login.provider == "openai_device_code" {
            if !matches!(self.pending_login, Some(PendingLogin::OpenAiAccount { .. })) {
                return;
            }
            self.upsert_login_progress_card(
                auth_progress::OPENAI_LOGIN_TITLE,
                login.message.clone(),
            );
            if let Some(code) = Self::extract_device_code_from_message(&login.message) {
                self.set_status_notice(format!("Login: enter {} at OpenAI", code));
            }
            return;
        }
        if login.provider == "grok_build_code" {
            if !matches!(self.pending_login, Some(PendingLogin::GrokBuild)) {
                return;
            }
            self.upsert_login_progress_card(
                auth_progress::GROK_BUILD_LOGIN_TITLE,
                login.message.clone(),
            );
            if let Some(code) = Self::extract_device_code_from_message(&login.message) {
                self.set_status_notice(format!("Login: enter {} at xAI", code));
            }
            return;
        }
        if login.provider == "jcode_code" {
            self.upsert_login_progress_card(
                auth_progress::JCODE_LOGIN_TITLE,
                login.message.clone(),
            );
            self.set_status_notice("Jcode account: waiting for browser approval");
            return;
        }
        // A callback may complete while the user is still typing a URL/code.
        // Never leave that authentication input armed as the next AI prompt.
        if !matches!(
            self.pending_login,
            Some(PendingLogin::MuseSubscription { .. })
        ) && self
            .pending_login
            .as_ref()
            .and_then(PendingLogin::telemetry_context)
            .is_some_and(|(provider, _)| provider == login.provider)
        {
            self.input.clear();
            self.cursor_pos = 0;
            self.pasted_contents.clear();
            self.clear_input_undo_history();
        }
        // Native Muse subscription progress (device code display): render only,
        // like copilot_code. This is pending approval, never a completed login.
        // Progress events carry the attempt id (`muse_subscription_code#<id>`)
        // and are accepted only while the same attempt is still pending and active.
        // (copilot_code keeps its dedicated handler above.)
        if let Some(attempt) = login.provider.strip_prefix("muse_subscription_code#") {
            let (is_match, is_cancelled) = match &self.pending_login {
                Some(PendingLogin::MuseSubscription {
                    attempt: pending_attempt,
                    cancelled,
                    ..
                }) if auth_muse_helpers::pending_attempt_matches(pending_attempt, attempt) => {
                    (true, cancelled.load(std::sync::atomic::Ordering::Acquire))
                }
                _ => (false, false),
            };
            if !is_match || is_cancelled {
                return;
            }
            if jcode_tui_messages::parse_collapsible_swarm_content(&login.message).is_some() {
                self.upsert_login_progress_card(
                    auth_progress::MUSE_LOGIN_TITLE,
                    login.message.clone(),
                );
            } else {
                self.push_display_message(DisplayMessage::system(login.message.clone()));
            }
            if let Some(code) = Self::extract_device_code_from_message(&login.message) {
                self.set_status_notice(format!("Login: enter {} at Meta", code));
            }
            return;
        }
        // Native Muse subscription approval: the background task placed the
        // credentials in the pending slot and never persisted. Take them here
        // on the main thread and save synchronously, but only when the event's
        // attempt id matches the currently pending attempt. Anything else
        // (cancelled, superseded, or cross-session) is ignored, and a missing
        // slot can never switch the provider.
        if self.take_muse_subscription_approval(&login) {
            return;
        }
        crate::auth::AuthStatus::invalidate_cache();
        crate::logging::event_info(
            "login_completed",
            vec![
                ("provider", login.provider.clone()),
                ("success", login.success.to_string()),
            ],
        );
        if let Some((provider, method)) = self
            .pending_login
            .as_ref()
            .and_then(PendingLogin::telemetry_context)
        {
            if login.success {
                if !matches!(
                    self.pending_login,
                    Some(PendingLogin::MuseSubscription { .. })
                ) {
                    crate::telemetry::record_auth_success(&provider, &method);
                }
            } else {
                let reason =
                    crate::auth::login_diagnostics::classify_auth_failure_message(&login.message);
                crate::telemetry::record_auth_failed_reason(&provider, &method, reason.label());
            }
        }
        if login.success {
            let replaced_login_card = auth_progress::login_card_title_for_provider(&login.provider)
                .is_some_and(|title| {
                    let completion = if login.provider == "openai" {
                        "✓ OpenAI login complete.".to_string()
                    } else if login.message.starts_with('✓') {
                        login.message.clone()
                    } else {
                        format!("✓ {}", login.message)
                    };
                    self.finish_login_progress(title, completion)
                });
            self.recent_authenticated_provider = Some((login.provider.clone(), Instant::now()));
            // A fresh login is exactly what the credential-failure breaker is
            // waiting for: give automatic retries a fresh budget.
            self.reset_credential_failure_breaker();
            self.auth_catalog_refresh_pending = true;
            self.invalidate_model_picker_cache();
            let suppress_first_run_login_noise = self.onboarding_flow_active()
                && !auth_muse_helpers::is_device_code_progress(&login.provider);
            if !suppress_first_run_login_noise && !replaced_login_card {
                self.push_display_message(DisplayMessage::system(login.message));
            }
            self.set_status_notice(format!("Login: {} ready", login.provider));
            if Self::login_provider_is_azure(&login.provider) {
                self.activate_azure_runtime_model_after_login();
            } else {
                let prefer_strongest = self.onboarding_should_prefer_strongest_model();
                if prefer_strongest {
                    self.onboarding_auto_model_selection_active
                        .store(true, std::sync::atomic::Ordering::Release);
                    *self
                        .onboarding_auto_model_selection_baseline
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                        Some(self.provider.model());
                }
                // Direct OpenAI-compatible logins already launched the
                // profile-specific catalog refresh and model activation before
                // publishing LoginCompleted. The generic auth refresh still
                // needs to rebuild routes and release the picker loading state,
                // but must not race it with a second model selection.
                let profile_activation_owns_selection = if let Some(profile) =
                    crate::provider_catalog::resolve_openai_compatible_profile_selection(
                        &login.provider,
                    ) {
                    if matches!(self.pending_login, Some(PendingLogin::Exchanging { .. })) {
                        self.start_openai_compatible_post_login_activation(
                            profile.id.to_string(),
                            profile.display_name.to_string(),
                        );
                    }
                    true
                } else {
                    false
                };
                self.trigger_provider_auth_changed(
                    Some(&login.provider),
                    prefer_strongest,
                    !profile_activation_owns_selection,
                );
            }
            // First-run onboarding: once the user has authenticated on a fresh
            // install, walk them through model selection -> continue/suggestions.
            self.maybe_begin_onboarding_flow_after_login();
        } else {
            let message = crate::auth::login_diagnostics::augment_auth_error_message(
                &login.provider,
                &login.message,
            );
            // During onboarding we route the failure to the recovery screen
            // (which explains next steps) instead of dumping a raw error message
            // and a status notice the user can miss.
            let replaced_login_card = auth_progress::login_card_title_for_provider(&login.provider)
                .is_some_and(|title| {
                    let retry = auth_progress::login_retry_command_for_provider(&login.provider);
                    self.finish_login_progress(
                        title,
                        format!("{title} failed: {message}\nRetry {retry}."),
                    )
                });
            if self.onboarding_flow_active() {
                self.onboarding_handle_login_failed(Some(message));
            } else {
                if !replaced_login_card {
                    self.push_display_message(DisplayMessage::error(message));
                }
                self.set_status_notice(format!("Login: {} failed", login.provider));
                self.onboarding_handle_login_failed(None);
            }
        }
        if !matches!(
            self.pending_login,
            Some(PendingLogin::MuseSubscription { .. })
        ) && self
            .pending_login
            .as_ref()
            .and_then(PendingLogin::telemetry_context)
            .is_some_and(|(provider, _)| provider == login.provider)
        {
            if let Some(PendingLogin::OpenAiAccount {
                device_fallback_cancelled: Some(cancelled),
                ..
            }) = &self.pending_login
            {
                cancelled.store(true, std::sync::atomic::Ordering::Release);
            }
            self.pending_login = None;
        }
    }

    async fn claude_token_exchange(
        verifier: String,
        input: String,
        label: &str,
        redirect_uri: Option<String>,
    ) -> Result<String, String> {
        let fallback_redirect_uri =
            redirect_uri.unwrap_or_else(|| crate::auth::oauth::claude::REDIRECT_URI.to_string());
        let redirect_uri =
            crate::auth::oauth::claude_redirect_uri_for_input(input.trim(), &fallback_redirect_uri);
        let oauth_tokens =
            crate::auth::oauth::exchange_claude_code(&verifier, input.trim(), &redirect_uri)
                .await
                .map_err(|e| e.to_string())?;

        crate::auth::oauth::save_claude_tokens_for_account(&oauth_tokens, label)
            .map_err(|e| format!("Failed to save tokens: {}", e))?;

        let profile_suffix = match crate::auth::oauth::update_claude_account_profile(
            label,
            &oauth_tokens.access_token,
        )
        .await
        {
            Ok(Some(email)) => format!(" (email: {})", mask_email(&email)),
            Ok(None) => String::new(),
            Err(e) => {
                crate::logging::warn(&format!(
                    "Claude login [{}] profile fetch failed: {}",
                    label, e
                ));
                String::new()
            }
        };

        Ok(format!(
            "Successfully logged in to Claude! (account: {}){}",
            label, profile_suffix
        ))
    }

    fn save_azure_config(
        endpoint: &str,
        model: &str,
        use_entra: bool,
        api_key: Option<&str>,
    ) -> anyhow::Result<()> {
        use crate::auth::azure;

        crate::provider_catalog::save_env_value_to_env_file(
            azure::ENDPOINT_ENV,
            azure::ENV_FILE,
            Some(endpoint),
        )?;
        crate::provider_catalog::save_env_value_to_env_file(
            azure::MODEL_ENV,
            azure::ENV_FILE,
            Some(model),
        )?;
        crate::provider_catalog::save_env_value_to_env_file(
            azure::USE_ENTRA_ENV,
            azure::ENV_FILE,
            Some(if use_entra { "1" } else { "0" }),
        )?;
        if let Some(api_key) = api_key {
            crate::provider_catalog::save_named_api_key(
                azure::ENV_FILE,
                azure::API_KEY_ENV,
                api_key,
            )?;
        }
        azure::apply_runtime_env()?;
        Ok(())
    }

    fn finish_azure_login(&mut self, use_entra: bool) {
        crate::auth::AuthStatus::invalidate_cache();
        if let Err(err) = crate::provider::activation::apply_azure_openai_runtime() {
            self.push_display_message(DisplayMessage::error(format!(
                "Failed to activate Azure OpenAI runtime: {}",
                err
            )));
            return;
        }
        crate::telemetry::record_auth_success(
            "azure",
            if use_entra { "entra_id" } else { "api_key" },
        );
        let auth_note = if use_entra {
            "Using Microsoft Entra ID through Azure DefaultAzureCredential. If you use Azure CLI auth, run az login and make sure the identity has the Cognitive Services OpenAI User role."
        } else {
            "Using the saved Azure OpenAI API key."
        };
        Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
            provider: "Azure OpenAI".to_string(),
            success: true,
            message: format!(
                "Azure OpenAI configuration saved.\n\n\
                 Stored at {}.\n\
                 {}\n\n\
                 Use /model after your Azure deployment exists. If the model list looks stale, run /refresh-model-list.",
                crate::storage::app_config_dir()
                    .expect("config directory resolved while saving Azure configuration")
                    .join(crate::auth::azure::ENV_FILE)
                    .display(),
                auth_note,
            ),
        }));
    }
}

#[cfg(test)]
fn save_tui_openai_compatible_api_base(
    api_base: &str,
) -> anyhow::Result<crate::provider_catalog::ResolvedOpenAiCompatibleProfile> {
    let trimmed = api_base.trim();
    if !trimmed.is_empty() {
        let normalized = crate::provider_catalog::normalize_api_base(trimmed).ok_or_else(|| {
            anyhow::anyhow!("OpenAI-compatible API base must be https://..., or http:// with a localhost/.local name or a bare IP address.")
        })?;
        crate::provider_catalog::save_env_value_to_env_file(
            "JCODE_OPENAI_COMPAT_API_BASE",
            crate::provider_catalog::OPENAI_COMPAT_PROFILE.env_file,
            Some(&normalized),
        )?;
    }
    Ok(crate::provider_catalog::resolve_openai_compatible_profile(
        crate::provider_catalog::OPENAI_COMPAT_PROFILE,
    ))
}

#[cfg(test)]
fn save_tui_openai_compatible_key(
    profile: crate::provider_catalog::OpenAiCompatibleProfile,
    key: &str,
) -> anyhow::Result<crate::provider_catalog::ResolvedOpenAiCompatibleProfile> {
    let resolved = crate::provider_catalog::resolve_openai_compatible_profile(profile);
    if resolved.requires_api_key {
        crate::provider_catalog::save_env_value_to_env_file(
            crate::provider_catalog::OPENAI_COMPAT_LOCAL_ENABLED_ENV,
            &resolved.env_file,
            None,
        )?;
        crate::provider_catalog::save_named_api_key(
            &resolved.env_file,
            &resolved.api_key_env,
            key.trim(),
        )?;
    } else {
        crate::provider_catalog::save_env_value_to_env_file(
            crate::provider_catalog::OPENAI_COMPAT_LOCAL_ENABLED_ENV,
            &resolved.env_file,
            Some("1"),
        )?;
        if key.trim().is_empty() {
            crate::provider_catalog::save_env_value_to_env_file(
                &resolved.api_key_env,
                &resolved.env_file,
                None,
            )?;
        } else {
            crate::provider_catalog::save_named_api_key(
                &resolved.env_file,
                &resolved.api_key_env,
                key.trim(),
            )?;
        }
    }
    Ok(resolved)
}

fn looks_like_oauth_callback_input(input: &str) -> bool {
    let input = input.trim();
    input.starts_with("http://")
        || input.starts_with("https://")
        || input.starts_with('?')
        || input.contains("code=")
        || input.contains("state=")
}

fn antigravity_input_requires_state_validation(input: &str, expected_state: Option<&str>) -> bool {
    expected_state.is_some() && looks_like_oauth_callback_input(input)
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
