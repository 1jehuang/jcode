use super::*;

struct Home {
    _directory: tempfile::TempDir,
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
}
impl Home {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let keys = ["JCODE_HOME", "JCODE_GLOBAL_HOME"];
        let previous = keys
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect();
        crate::env::set_var("JCODE_HOME", directory.path());
        crate::env::set_var("JCODE_GLOBAL_HOME", directory.path().join("global"));
        crate::config::Config::invalidate_cache();
        Self {
            _directory: directory,
            previous,
        }
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        for (key, value) in self.previous.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
        crate::config::Config::invalidate_cache();
        crate::auth::AuthStatus::invalidate_cache();
    }
}

fn pending(_app: &App, attempt: &str) -> PendingLogin {
    PendingLogin::Copilot {
        attempt: attempt.into(),
        cancelled: Arc::new(AtomicBool::new(false)),
        approved: Arc::new(Mutex::new(Some(ApprovedCopilotLogin {
            login: CopilotLogin::begin(Some("tenant.ghe.com")).unwrap(),
            token: "gho_tui_approval_fixture".into(),
            username: "fixture".into(),
        }))),
    }
}
fn event(attempt: &str) -> LoginCompleted {
    LoginCompleted {
        provider: format!("copilot#{attempt}"),
        success: true,
        message: "approved".into(),
    }
}

#[test]
fn copilot_cancel_and_replacement_reject_late_secret_handoffs() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut app = crate::tui::app::tests::create_test_app();
    app.begin_pending_login(pending(&app, "first"));
    let cancelled = match &app.pending_login {
        Some(PendingLogin::Copilot { cancelled, .. }) => cancelled.clone(),
        _ => unreachable!(),
    };
    let previous = app.pending_login.take().unwrap();
    app.handle_login_input(previous, "/cancel".to_string());
    assert!(cancelled.load(Ordering::Acquire));
    assert!(app.prepare_copilot_login_event(event("first")).is_none());
    assert!(!copilot::saved_hosts_path().exists());
    app.begin_pending_login(pending(&app, "second"));
    app.begin_pending_login(PendingLogin::Remote);
    assert!(app.prepare_copilot_login_event(event("second")).is_none());
    assert!(matches!(app.pending_login, Some(PendingLogin::Remote)));
    assert!(!copilot::saved_hosts_path().exists());
}

#[test]
fn copilot_only_matching_attempt_saves_once_on_the_main_thread() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut app = crate::tui::app::tests::create_test_app();
    app.begin_pending_login(pending(&app, "current"));
    let history = app.display_messages.len();
    assert!(
        app.prepare_copilot_login_event(LoginCompleted {
            provider: "copilot".into(),
            success: true,
            message: "unscoped".into(),
        })
        .is_none()
    );
    assert!(app.prepare_copilot_login_event(event("other-ui")).is_none());
    let progress = LoginCompleted {
        provider: "copilot_code#other-ui".into(),
        success: true,
        message: "stale code".into(),
    };
    assert!(app.prepare_copilot_login_event(progress).is_none());
    assert_eq!(app.display_messages.len(), history);
    assert!(!copilot::saved_hosts_path().exists());
    let approved = app.prepare_copilot_login_event(event("current")).unwrap();
    assert!(approved.success);
    assert_eq!(approved.provider, "copilot");
    assert!(super::super::auth_muse_helpers::is_completed_login(
        &approved
    ));
    assert_eq!(
        copilot::CopilotEndpoints::load().unwrap().host,
        "tenant.ghe.com"
    );
    let data: serde_json::Value = crate::storage::read_json(&copilot::saved_hosts_path()).unwrap();
    assert_eq!(
        data["tenant.ghe.com"]["oauth_token"],
        "gho_tui_approval_fixture"
    );
    assert!(app.prepare_copilot_login_event(event("current")).is_none());
}

#[test]
fn copilot_stale_config_and_missing_slot_cannot_claim_success() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut app = crate::tui::app::tests::create_test_app();
    app.begin_pending_login(pending(&app, "current"));
    crate::config::Config::set_copilot_premium(Some("0")).unwrap();
    let failure = app.prepare_copilot_login_event(event("current")).unwrap();
    assert!(!failure.success);
    assert!(!copilot::saved_hosts_path().exists());
    assert!(app.prepare_copilot_login_event(event("current")).is_none());
    assert!(!super::super::auth_muse_helpers::is_completed_login(
        &event("current")
    ));
}

#[test]
fn copilot_activation_preserves_a_later_model_choice_and_redacts_approved_tokens() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut app = crate::tui::app::tests::create_test_app();
    app.provider = Arc::new(ChoiceProvider(Mutex::new("first-model".into())));
    app.begin_pending_login(pending(&app, "current"));
    let debug = format!("{:?}", app.pending_login);
    assert!(!debug.contains("gho_tui_approval_fixture"));
    app.provider.set_model("later-choice").unwrap();
    app.handle_login_completed(event("current"));
    assert_eq!(app.provider.model(), "later-choice");
}

struct ChoiceProvider(Mutex<String>);
#[async_trait::async_trait]
impl crate::provider::Provider for ChoiceProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        anyhow::bail!("Offline fixture")
    }
    fn name(&self) -> &str {
        "choice-fixture"
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self(Mutex::new(self.0.lock().unwrap().clone())))
    }
    fn model(&self) -> String {
        self.0.lock().unwrap().clone()
    }
    fn set_model(&self, model: &str) -> anyhow::Result<()> {
        *self.0.lock().unwrap() = model.into();
        Ok(())
    }
}
