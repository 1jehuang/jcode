use super::super::{App, DisplayMessage, helpers::copy_to_clipboard};
use super::auth_types::PendingLogin;
use crate::auth::copilot::{self, CopilotLogin};
use crate::bus::{Bus, BusEvent, LoginCompleted};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub(in crate::tui::app) struct ApprovedCopilotLogin {
    login: CopilotLogin,
    token: String,
    username: String,
}
impl std::fmt::Debug for ApprovedCopilotLogin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ApprovedCopilotLogin([redacted])")
    }
}

impl PendingLogin {
    pub(super) fn cancel_copilot(&self) {
        if let Self::Copilot {
            cancelled,
            approved,
            ..
        } = self
        {
            cancelled.store(true, Ordering::Release);
            if let Ok(mut slot) = approved.lock() {
                *slot = None;
            }
        }
    }
}

impl App {
    pub(in crate::tui::app) fn handle_login_completed(&mut self, login: LoginCompleted) {
        if let Some(login) = self.prepare_copilot_login_event(login) {
            self.handle_prepared_login_completed(login);
        }
    }

    pub(super) fn start_copilot_login(&mut self) {
        let login = match CopilotLogin::begin(None) {
            Ok(login) => login,
            Err(error) => {
                self.push_display_message(DisplayMessage::error(format!("Copilot login: {error}")));
                return;
            }
        };
        let attempt = crate::id::new_id("copilot");
        let cancelled = Arc::new(AtomicBool::new(false));
        let approved = Arc::new(Mutex::new(None));
        self.begin_pending_login(PendingLogin::Copilot {
            attempt: attempt.clone(),
            cancelled: cancelled.clone(),
            approved: approved.clone(),
        });
        self.onboarding_auto_model_selection_active
            .store(false, Ordering::Release);
        self.set_status_notice("Login: copilot device flow...");
        self.upsert_login_progress_card(
            super::auth_progress::COPILOT_LOGIN_TITLE,
            "Copilot login: requesting GitHub device code...\nType /cancel to abort.".into(),
        );
        tokio::spawn(async move {
            let stopped =
                || cancelled.load(Ordering::Acquire) || Arc::strong_count(&cancelled) == 1;
            let flow = async {
                let endpoints = login.endpoints()?;
                let client = crate::provider::shared_http_client();
                let challenge =
                    copilot::initiate_device_flow_with_endpoints(&client, &endpoints).await?;
                if stopped() {
                    return Ok::<_, anyhow::Error>(None);
                }
                let clipboard_ok = copy_to_clipboard(&challenge.user_code);
                let browser_opened = Self::open_auth_browser(&challenge.verification_uri);
                let qr = jcode_terminal_prompt::qr::markdown_section_for_tui(
                    &challenge.verification_uri,
                    "Scan this on another device to open the GitHub verification page:",
                );
                Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                    provider: format!("copilot_code#{attempt}"),
                    success: true,
                    message: super::auth_progress::encode_device_login_card(
                        &endpoints.host,
                        &challenge.verification_uri,
                        Some(&challenge.user_code),
                        clipboard_ok,
                        browser_opened,
                        "Waiting for GitHub authorization",
                        "Type /cancel to abort",
                        &format!(
                            "Enter code `{}` at {} and approve access.\n\n{}",
                            challenge.user_code,
                            endpoints.host,
                            qr.as_deref().unwrap_or("")
                        ),
                    ),
                }));
                let token = tokio::time::timeout(
                    std::time::Duration::from_secs(challenge.expires_in),
                    copilot::poll_for_access_token_with_endpoints(
                        &client,
                        &challenge.device_code,
                        challenge.interval,
                        &endpoints,
                    ),
                )
                .await
                .map_err(|_| anyhow::anyhow!("GitHub device code expired; start a new login"))??;
                copilot::exchange_github_token_with_endpoints(&client, &token, &endpoints).await?;
                let username =
                    copilot::fetch_github_username_with_endpoints(&client, &token, &endpoints)
                        .await
                        .unwrap_or_else(|_| "unknown".into());
                Ok(Some(ApprovedCopilotLogin {
                    login,
                    token,
                    username,
                }))
            };
            let result = tokio::select! {
                result = flow => result,
                _ = async { while !stopped() { tokio::time::sleep(std::time::Duration::from_millis(100)).await; } } => return,
            };
            if stopped() {
                return;
            }
            let (success, message) = match result {
                Ok(Some(grant)) => {
                    let Ok(mut slot) = approved.lock() else {
                        return;
                    };
                    if stopped() {
                        return;
                    }
                    *slot = Some(grant);
                    (true, "Copilot approved; finalizing...".into())
                }
                Ok(None) => return,
                Err(error) => (false, format!("Copilot login failed: {error}")),
            };
            if !stopped() {
                Bus::global().publish(BusEvent::LoginCompleted(LoginCompleted {
                    provider: format!("copilot#{attempt}"),
                    success,
                    message,
                }));
            }
        });
    }

    /// Only this UI's pending attempt may consume the secret slot and persist it.
    pub(in crate::tui::app) fn prepare_copilot_login_event(
        &mut self,
        event: LoginCompleted,
    ) -> Option<LoginCompleted> {
        let progress = event.provider.strip_prefix("copilot_code#");
        let attempt = progress.or_else(|| event.provider.strip_prefix("copilot#"));
        let Some(attempt) = attempt else {
            return (!matches!(event.provider.as_str(), "copilot" | "copilot_code"))
                .then_some(event);
        };
        let slot = match &self.pending_login {
            Some(PendingLogin::Copilot {
                attempt: pending,
                cancelled,
                approved,
                ..
            }) if attempt == pending && !cancelled.load(Ordering::Acquire) => approved.clone(),
            _ => return None,
        };
        if progress.is_some() {
            self.upsert_login_progress_card(
                super::auth_progress::COPILOT_LOGIN_TITLE,
                event.message.clone(),
            );
            return None;
        }
        let completion = if event.success {
            let Ok(mut slot) = slot.lock() else {
                return None;
            };
            let grant = slot.take()?;
            match grant.login.finish(&grant.token, &grant.username) {
                Ok(()) => LoginCompleted {
                    provider: "copilot".into(),
                    success: true,
                    message: format!(
                        "Authenticated as {} via GitHub Copilot.\n\nCopilot models are now available in /model.",
                        grant.username
                    ),
                },
                Err(error) => LoginCompleted {
                    provider: "copilot".into(),
                    success: false,
                    message: format!("Copilot approved but saving failed: {error}"),
                },
            }
        } else {
            LoginCompleted {
                provider: "copilot".into(),
                success: false,
                message: event.message.clone(),
            }
        };
        // The caller handles this immediately, without an unscoped bus event
        // that could complete a cancelled or replacement attempt in another UI.
        Some(completion)
    }
}

#[cfg(test)]
#[path = "auth_copilot_tests.rs"]
mod tests;
