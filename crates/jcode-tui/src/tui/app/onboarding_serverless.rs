//! Onboarding page: turn on the serverless Jcode runtime.
//!
//! Shown once, after the user has a working model login. Serverless needs a
//! Jcode account, so the page creates one in place: pick an email we detected
//! from another tool's login, type a different one, or continue with Google in
//! the browser. A six-digit code proves the email, the backend creates the
//! account on first verify, and the account starts with the free monthly
//! serverless session hours. Local sessions remain unrestricted. Tools still
//! run on the user's own computer by default.
//!
//! There is no skip or local-only path on this page. The choice is saved to
//! `features.serverless` so the page never shows again. Rehearsals
//! (`--onboarding-sim`, Alt+5) never send email, call the account API, or save.

use super::App;
use super::onboarding_flow::OnboardingPhase;
use crate::serverless::gateway::client_view::Choice;
use crossterm::event::KeyCode;
use std::sync::{Arc, Mutex};

/// Free serverless session hours every account gets per month. Shown on the
/// page. Metering is enforced server side.
pub(crate) const SERVERLESS_FREE_HOURS_PER_MONTH: u32 = 50;

/// What a background account request reported back.
#[derive(Debug, Clone)]
pub(crate) enum ServerlessAsync {
    /// The sign-in email was sent.
    CodeSent(crate::account_login::EmailLogin),
    /// The account is created/signed in and its key is saved.
    SignedIn {
        email: String,
        account_id: Option<String>,
    },
    /// The typed code was wrong.
    BadCode { attempts_remaining: Option<u32> },
    /// The code expired or was used up. Back to email entry.
    Expired,
    /// Something failed. Message is safe to show.
    Failed(String),
}

/// Result slot a background task fills and the tick drains.
#[derive(Clone, Default)]
pub(crate) struct AsyncSlot(
    Arc<Mutex<Option<ServerlessAsync>>>,
    Arc<Mutex<Option<tokio::task::AbortHandle>>>,
);

impl AsyncSlot {
    fn cancel(&mut self) {
        if let Some(task) = self.1.lock().unwrap_or_else(|e| e.into_inner()).take() {
            task.abort();
        }
        *self = Self::default();
    }

    fn spawn<F>(&self, handle: &tokio::runtime::Handle, fut: F)
    where
        F: std::future::Future<Output = ServerlessAsync> + Send + 'static,
    {
        let slot = self.clone();
        let task = handle.spawn(async move {
            slot.put(fut.await);
        });
        *self.1.lock().unwrap_or_else(|e| e.into_inner()) = Some(task.abort_handle());
    }
    fn put(&self, value: ServerlessAsync) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(value);
        }
    }
    fn take(&self) -> Option<ServerlessAsync> {
        self.0.lock().ok().and_then(|mut slot| slot.take())
    }
}

impl std::fmt::Debug for AsyncSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AsyncSlot")
    }
}

/// Slots are compared by identity so `OnboardingPhase` can stay `Eq`.
impl PartialEq for AsyncSlot {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for AsyncSlot {}

/// One choosable row on the first serverless screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ServerlessOption {
    /// Use an email detected from another tool's login.
    Email { email: String, sources: String },
    /// Already signed in to a Jcode account: just turn serverless on.
    UseAccount { email: String },
    /// Type a different email.
    OtherEmail,
    /// Sign in with Google in the browser (device approval page).
    Google,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ServerlessStep {
    Choose,
    EnterEmail,
    EnterCode {
        email: String,
    },
    /// Waiting on a browser approval (Google).
    Browser,
}

/// State for the serverless onboarding page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServerlessPage {
    pub(crate) step: ServerlessStep,
    pub(crate) options: Vec<ServerlessOption>,
    pub(crate) cursor: usize,
    pub(crate) input: String,
    pub(crate) busy: bool,
    pub(crate) error: Option<String>,
    pub(crate) slot: AsyncSlot,
    login: Option<LoginHandle>,
}

/// Wraps the in-memory email login secret so the page can stay `Eq`.
#[derive(Debug, Clone)]
struct LoginHandle(crate::account_login::EmailLogin);
impl PartialEq for LoginHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.email() == other.0.email()
    }
}
impl Eq for LoginHandle {}

impl ServerlessPage {
    pub(crate) fn new(signed_in_as: Option<String>, detected: Vec<(String, String)>) -> Self {
        let mut options = Vec::new();
        if let Some(email) = signed_in_as {
            options.push(ServerlessOption::UseAccount { email });
        } else {
            for (email, sources) in detected.into_iter().take(3) {
                options.push(ServerlessOption::Email { email, sources });
            }
            options.push(ServerlessOption::OtherEmail);
            options.push(ServerlessOption::Google);
        }
        Self {
            step: ServerlessStep::Choose,
            options,
            cursor: 0,
            input: String::new(),
            busy: false,
            error: None,
            slot: AsyncSlot::default(),
            login: None,
        }
    }

    pub(crate) fn view(&self) -> crate::tui::ServerlessView {
        use crate::tui::ServerlessViewStep as V;
        crate::tui::ServerlessView {
            step: match &self.step {
                ServerlessStep::Choose => V::Choose,
                ServerlessStep::EnterEmail => V::EnterEmail,
                ServerlessStep::EnterCode { email } => V::EnterCode {
                    email: email.clone(),
                },
                ServerlessStep::Browser => V::Browser,
            },
            options: self
                .options
                .iter()
                .map(|option| match option {
                    ServerlessOption::Email { email, sources } => {
                        (email.clone(), format!("from {sources}"), false)
                    }
                    ServerlessOption::UseAccount { email } => (
                        format!("Turn on for {email}"),
                        "(recommended)".into(),
                        false,
                    ),
                    ServerlessOption::OtherEmail => {
                        ("Use a different email".into(), String::new(), false)
                    }
                    ServerlessOption::Google => {
                        ("Continue with Google".into(), "opens browser".into(), false)
                    }
                })
                .collect(),
            cursor: self.cursor,
            input: self.input.clone(),
            busy: self.busy,
            error: self.error.clone(),
            free_hours: SERVERLESS_FREE_HOURS_PER_MONTH,
        }
    }

    pub(crate) fn current(&self) -> &ServerlessOption {
        &self.options[self.cursor.min(self.options.len() - 1)]
    }
}

impl App {
    /// Whether to show the serverless page now: the user has not chosen yet,
    /// or this is a rehearsal.
    pub(super) fn onboarding_should_offer_serverless(&self) -> bool {
        self.onboarding_sim_active() || crate::config::Config::load().features.serverless.is_none()
    }

    pub(super) fn onboarding_open_serverless(&mut self) {
        let sim = self.onboarding_sim_active();
        let signed_in_as = if sim {
            None
        } else {
            crate::subscription_catalog::configured_api_key().and_then(|_| {
                crate::provider_catalog::load_env_value_from_env_or_config(
                    crate::subscription_catalog::JCODE_ACCOUNT_EMAIL_ENV,
                    crate::subscription_catalog::JCODE_ENV_FILE,
                )
            })
        };
        let detected = crate::detected_emails::detected_emails()
            .into_iter()
            .map(|d| (d.email, d.sources.join(", ")))
            .collect();
        self.set_onboarding_phase(OnboardingPhase::Serverless {
            page: ServerlessPage::new(signed_in_as, detected),
        });
        self.set_status_notice("Serverless Jcode: pick an email to create your free account");
    }

    fn serverless_page_mut(&mut self) -> Option<&mut ServerlessPage> {
        match self.onboarding_flow.as_mut().map(|f| &mut f.phase) {
            Some(OnboardingPhase::Serverless { page }) => Some(page),
            _ => None,
        }
    }

    /// Leave the page and continue onboarding.
    fn onboarding_finish_serverless(&mut self, email: String, account_id: Option<String>) {
        if self.onboarding_sim_active() {
            self.set_status_notice("Serverless on (rehearsal, not saved)");
        } else {
            let mut config = crate::config::Config::load();
            config.features.serverless = Some(true);
            if let Err(err) = config.save() {
                crate::logging::warn(&format!("failed to save serverless choice: {err}"));
                self.set_status_notice("Signed in, but could not save serverless mode. Use jcode --serverless on the next launch.");
            } else {
                if let Some(account_id) = account_id {
                    self.stage_setup_for_hosted_launch(&account_id);
                }
                self.set_status_notice(format!(
                    "Serverless on for {email}: the serverless runtime is free. Local sessions remain unrestricted. Takes effect next launch."
                ));
            }
        }
        self.set_onboarding_phase(OnboardingPhase::ModelSelect);
        self.onboarding_after_model_select();
    }

    /// Keys for the serverless page. Returns true if consumed.
    pub(super) fn handle_onboarding_serverless_key(&mut self, code: KeyCode) -> bool {
        let sim = self.onboarding_sim_active();
        let Some(page) = self.serverless_page_mut() else {
            return false;
        };
        if page.busy {
            // Only Esc works while a request is in flight.
            if code == KeyCode::Esc {
                page.busy = false;
                page.slot.cancel();
                page.login = None;
                page.input.clear();
                page.step = ServerlessStep::Choose;
                page.error = None;
                self.note_setup_choice(Choice::ServerlessBack);
            }
            return true;
        }
        match page.step.clone() {
            ServerlessStep::Choose => match code {
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab | KeyCode::Left => {
                    let len = page.options.len();
                    page.cursor = (page.cursor + len - 1) % len;
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab | KeyCode::Right => {
                    page.cursor = (page.cursor + 1) % page.options.len();
                }
                // No skip path: the account chooser requires a choice.
                KeyCode::Enter | KeyCode::Char(' ') => {
                    page.error = None;
                    match page.current().clone() {
                        ServerlessOption::Email { email, .. } => {
                            self.note_setup_choice(Choice::ServerlessDetectedEmail);
                            self.serverless_sign_in_detected(email, sim)
                        }
                        ServerlessOption::UseAccount { email } => {
                            self.note_setup_choice(Choice::ServerlessUseAccount);
                            let account_id =
                                crate::provider_catalog::load_env_value_from_env_or_config(
                                    crate::subscription_catalog::JCODE_ACCOUNT_ID_ENV,
                                    crate::subscription_catalog::JCODE_ENV_FILE,
                                );
                            self.onboarding_finish_serverless(email, account_id)
                        }
                        ServerlessOption::OtherEmail => {
                            page.step = ServerlessStep::EnterEmail;
                            page.input.clear();
                            self.note_setup_choice(Choice::ServerlessOtherEmail);
                        }
                        ServerlessOption::Google => {
                            self.note_setup_choice(Choice::ServerlessGoogle);
                            self.serverless_start_browser(sim);
                        }
                    }
                }
                _ => {}
            },
            ServerlessStep::EnterEmail => match code {
                KeyCode::Esc => {
                    page.step = ServerlessStep::Choose;
                    page.error = None;
                    self.note_setup_choice(Choice::ServerlessBack);
                }
                KeyCode::Backspace => {
                    page.input.pop();
                }
                KeyCode::Enter => {
                    let email = page.input.trim().to_lowercase();
                    if !email.contains('@') || !email.contains('.') {
                        page.error = Some("Enter a valid email address.".to_string());
                    } else {
                        self.serverless_send_code(email, sim);
                    }
                }
                KeyCode::Char(c) if !c.is_whitespace() && page.input.len() < 254 => {
                    page.input.push(c);
                }
                _ => {}
            },
            ServerlessStep::EnterCode { .. } => match code {
                KeyCode::Esc => {
                    page.step = ServerlessStep::Choose;
                    page.error = None;
                    page.login = None;
                    self.note_setup_choice(Choice::ServerlessBack);
                }
                KeyCode::Backspace => {
                    page.input.pop();
                }
                KeyCode::Char(c) if c.is_ascii_digit() && page.input.len() < 6 => {
                    page.input.push(c);
                    if page.input.len() == 6 {
                        self.serverless_verify_code(sim);
                    }
                }
                KeyCode::Enter => self.serverless_verify_code(sim),
                _ => {}
            },
            ServerlessStep::Browser => {
                if code == KeyCode::Esc {
                    page.step = ServerlessStep::Choose;
                    self.note_setup_choice(Choice::ServerlessBack);
                }
            }
        }
        true
    }

    fn serverless_spawn<F>(&mut self, fut: F)
    where
        F: std::future::Future<Output = ServerlessAsync> + Send + 'static,
    {
        let Some(page) = self.serverless_page_mut() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            page.error = Some("Account sign-in needs the async runtime.".to_string());
            return;
        };
        page.busy = true;
        page.error = None;
        page.slot.spawn(&handle, fut);
    }

    fn serverless_send_code(&mut self, email: String, sim: bool) {
        if let Some(page) = self.serverless_page_mut() {
            // Keep the email and its retry action until delivery is confirmed.
            if sim {
                page.input.clear();
                page.step = ServerlessStep::EnterCode {
                    email: email.clone(),
                };
                page.error = Some("Rehearsal: no email sent. Type any 6 digits.".to_string());
                return;
            }
        }
        self.serverless_spawn(async move {
            let client = crate::provider::shared_http_client();
            match crate::account_login::start_email(&client, &email).await {
                Ok(login) => ServerlessAsync::CodeSent(login),
                Err(err) => {
                    ServerlessAsync::Failed(crate::account_login::email_start_error_message(&err))
                }
            }
        });
    }

    /// A detected email: prove it with the matching local login (Codex,
    /// ChatGPT, Gemini, Antigravity) so no code is needed. Falls back to
    /// emailing a code when no such login is available or accepted.
    fn serverless_sign_in_detected(&mut self, email: String, sim: bool) {
        if sim {
            // Rehearsal: no network and no keys. Mirror the real outcome:
            // signed straight in when a local login can prove this email.
            if crate::account_login::has_local_identity_for(&email) {
                if let Some(page) = self.serverless_page_mut() {
                    page.slot.put(ServerlessAsync::SignedIn {
                        email,
                        account_id: None,
                    });
                }
            } else {
                self.serverless_send_code(email, sim);
            }
            return;
        }
        self.serverless_spawn(async move {
            let client = crate::provider::shared_http_client();
            if let Ok(Some(approved)) =
                crate::account_login::sign_in_with_local_identity(&client, &email).await
            {
                return match crate::account_login::save(&approved) {
                    Ok(()) => ServerlessAsync::SignedIn {
                        email: approved.email,
                        account_id: Some(approved.account_id),
                    },
                    Err(err) => ServerlessAsync::Failed(err.to_string()),
                };
            }
            match crate::account_login::start_email(&client, &email).await {
                Ok(login) => ServerlessAsync::CodeSent(login),
                Err(err) => {
                    ServerlessAsync::Failed(crate::account_login::email_start_error_message(&err))
                }
            }
        });
    }

    fn serverless_verify_code(&mut self, sim: bool) {
        let Some(page) = self.serverless_page_mut() else {
            return;
        };
        let code = page.input.clone();
        if code.len() < 6 {
            return;
        }
        if sim {
            let email = match &page.step {
                ServerlessStep::EnterCode { email } => email.clone(),
                _ => String::new(),
            };
            page.slot.put(ServerlessAsync::SignedIn {
                email,
                account_id: None,
            });
            return;
        }
        let Some(LoginHandle(login)) = page.login.clone() else {
            page.error = Some("Still sending the email. Try again in a moment.".to_string());
            return;
        };
        self.serverless_spawn(async move {
            use crate::account_login::EmailCodeResult;
            let client = crate::provider::shared_http_client();
            match crate::account_login::verify_email(&client, &login, &code).await {
                Ok(EmailCodeResult::Approved(approved)) => {
                    match crate::account_login::save(&approved) {
                        Ok(()) => ServerlessAsync::SignedIn {
                            email: approved.email,
                            account_id: Some(approved.account_id),
                        },
                        Err(err) => ServerlessAsync::Failed(err.to_string()),
                    }
                }
                Ok(EmailCodeResult::Incorrect { attempts_remaining }) => {
                    ServerlessAsync::BadCode { attempts_remaining }
                }
                Ok(EmailCodeResult::Expired) => ServerlessAsync::Expired,
                Err(err) => ServerlessAsync::Failed(err.to_string()),
            }
        });
    }

    fn serverless_start_browser(&mut self, sim: bool) {
        if let Some(page) = self.serverless_page_mut() {
            page.step = ServerlessStep::Browser;
            if sim {
                page.slot.put(ServerlessAsync::SignedIn {
                    email: "you@gmail.com".to_string(),
                    account_id: None,
                });
                return;
            }
        }
        self.serverless_spawn(async move {
            let client = crate::provider::shared_http_client();
            let flow = match crate::account_login::start(&client).await {
                Ok(flow) => flow,
                Err(err) => return ServerlessAsync::Failed(err.to_string()),
            };
            if !App::open_auth_browser(flow.auth_url()) {
                return ServerlessAsync::Failed(
                    "Could not open the browser. Try again or sign in by email.".into(),
                );
            }
            loop {
                if flow.is_expired() {
                    return ServerlessAsync::Failed("Browser sign-in timed out.".to_string());
                }
                tokio::time::sleep(flow.interval()).await;
                match crate::account_login::poll(&client, &flow).await {
                    Ok(crate::account_login::LoginPoll::Approved(approved)) => {
                        return match crate::account_login::save(&approved) {
                            Ok(()) => ServerlessAsync::SignedIn {
                                email: approved.email,
                                account_id: Some(approved.account_id),
                            },
                            Err(err) => ServerlessAsync::Failed(err.to_string()),
                        };
                    }
                    Ok(crate::account_login::LoginPoll::Pending) => {}
                    Ok(crate::account_login::LoginPoll::SlowDown { retry_after }) => {
                        tokio::time::sleep(retry_after).await;
                    }
                    Ok(other) => {
                        return ServerlessAsync::Failed(format!(
                            "Browser sign-in ended: {other:?}"
                        ));
                    }
                    Err(err) if err.is_temporary() => {}
                    Err(err) => return ServerlessAsync::Failed(err.to_string()),
                }
            }
        });
    }

    /// Drain background results. Returns true if the page changed.
    pub(super) fn onboarding_tick_serverless(&mut self) -> bool {
        let Some(page) = self.serverless_page_mut() else {
            return false;
        };
        let Some(result) = page.slot.take() else {
            return false;
        };
        page.busy = false;
        match result {
            ServerlessAsync::CodeSent(login) => {
                if !matches!(page.step, ServerlessStep::EnterCode { .. }) {
                    page.input.clear();
                    page.step = ServerlessStep::EnterCode {
                        email: login.email().to_string(),
                    };
                }
                page.login = Some(LoginHandle(login));
                page.error = None;
            }
            ServerlessAsync::SignedIn { email, account_id } => {
                self.onboarding_finish_serverless(email, account_id);
            }
            ServerlessAsync::BadCode { attempts_remaining } => {
                page.input.clear();
                page.error = Some(match attempts_remaining {
                    Some(n) => format!("That code is not correct. {n} tries left."),
                    None => "That code is not correct.".to_string(),
                });
            }
            ServerlessAsync::Expired => {
                page.input.clear();
                page.login = None;
                page.step = ServerlessStep::Choose;
                page.error = Some("That code expired. Pick your email again.".to_string());
            }
            ServerlessAsync::Failed(message) => {
                if matches!(page.step, ServerlessStep::Browser) {
                    page.step = ServerlessStep::Choose;
                }
                page.error = Some(message);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::SERVERLESS_FREE_HOURS_PER_MONTH;

    #[test]
    fn failed_email_start_preserves_address_and_retry_screen() {
        use super::{OnboardingPhase, ServerlessPage, ServerlessStep};
        use crate::tui::app::onboarding_flow::OnboardingFlow;
        let mut app = crate::tui::app::tests::create_test_app();
        let mut page = ServerlessPage::new(None, vec![]);
        page.step = ServerlessStep::EnterEmail;
        page.input = "me@example.test".into();
        let mut flow = OnboardingFlow::begin();
        flow.phase = OnboardingPhase::Serverless { page };
        app.onboarding_flow = Some(flow);
        // No runtime on this thread: the request cannot start, no email is sent.
        app.serverless_send_code("me@example.test".into(), false);
        let page = app.serverless_page_mut().unwrap();
        assert!(page.error.is_some());
        assert_eq!(page.step, ServerlessStep::EnterEmail);
        assert_eq!(page.input, "me@example.test");
        assert!(!page.busy);
    }

    #[tokio::test]
    async fn cancelled_signup_drops_pending_request_before_it_can_finish() {
        let mut slot = super::AsyncSlot::default();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        slot.spawn(&tokio::runtime::Handle::current(), async move {
            rx.await.unwrap();
            super::ServerlessAsync::SignedIn {
                email: "unexpected".into(),
                account_id: None,
            }
        });
        tokio::task::yield_now().await;
        slot.cancel();
        tokio::task::yield_now().await;
        assert!(tx.send(()).is_err());
        assert!(slot.take().is_none());
    }

    #[test]
    fn serverless_free_allowance_is_fifty_session_hours_per_month() {
        assert_eq!(SERVERLESS_FREE_HOURS_PER_MONTH, 50);
    }
}

#[cfg(test)]
mod no_skip_tests {
    use super::*;

    #[test]
    fn account_chooser_has_no_local_only_option() {
        for signed_in in [None, Some("a@b.c".to_string())] {
            let page = ServerlessPage::new(signed_in, vec![("x@y.z".into(), "git".into())]);
            assert!(
                page.view()
                    .options
                    .iter()
                    .all(|(label, _, skip)| { !skip && !label.to_lowercase().contains("local") })
            );
        }
    }
}
