use super::*;
use crate::tui::app::auth::claude_login::tests::TestHome;

#[derive(Clone, Default)]
struct WindowAccount(
    Arc<std::sync::Mutex<Option<jcode_provider_core::AccountPin>>>,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<std::sync::atomic::AtomicUsize>,
);
#[async_trait::async_trait]
impl crate::provider::Provider for WindowAccount {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        panic!("account selection must not infer")
    }
    fn on_auth_changed(&self) {
        self.2.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    fn name(&self) -> &str {
        "OpenAI"
    }
    fn model(&self) -> String {
        "arbitrary-future-model".into()
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(self.clone())
    }
    fn credential_mode(&self) -> jcode_provider_core::CredentialMode {
        if self.1.load(std::sync::atomic::Ordering::Acquire) {
            jcode_provider_core::CredentialMode::ApiKey
        } else {
            jcode_provider_core::CredentialMode::OAuth
        }
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(if self.1.load(std::sync::atomic::Ordering::Acquire) {
            jcode_provider_core::ResolvedCredential::ApiKey
        } else {
            jcode_provider_core::ResolvedCredential::Oauth
        })
    }
    fn oauth_account_pin(&self) -> Option<jcode_provider_core::AccountPin> {
        self.0.lock().unwrap().clone()
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.0.lock().unwrap().as_ref().map(|pin| pin.label.clone())
    }
    fn oauth_account_scope(&self) -> jcode_provider_core::AccountScope {
        jcode_provider_core::AccountScope::from_pin(self.oauth_account_pin())
    }
    fn set_account_pin(
        &self,
        kind: jcode_provider_core::AccountProviderKind,
        pin: Option<jcode_provider_core::AccountPin>,
    ) -> anyhow::Result<()> {
        if kind != jcode_provider_core::AccountProviderKind::OpenAi {
            anyhow::ensure!(pin.is_none(), "inactive provider unavailable");
            return Ok(());
        }
        *self.0.lock().unwrap() = pin
            .as_ref()
            .map(crate::auth::account_pins::normalize_openai_pin)
            .transpose()?;
        Ok(())
    }
    fn set_route_selection(
        &self,
        selection: &crate::provider::RouteSelection,
    ) -> anyhow::Result<()> {
        let label = selection
            .account_label()
            .ok_or_else(|| anyhow::anyhow!("account required"))?;
        *self.0.lock().unwrap() = Some(crate::auth::account_pins::openai_pin(label)?);
        Ok(())
    }
}
struct RestoreOverride(Option<String>);
impl Drop for RestoreOverride {
    fn drop(&mut self) {
        crate::auth::codex::set_active_account_override(self.0.take());
    }
}

#[test]
fn local_account_switch_changes_only_this_window_and_persists_its_identity() {
    let _home = TestHome::new();
    let _override = RestoreOverride(crate::auth::codex::get_active_account_override());
    let first = crate::auth::codex::upsert_account_from_tokens(
        "first",
        "first-window-grant",
        "first-window-refresh",
        None,
        Some(i64::MAX),
    )
    .unwrap();
    let second = crate::auth::codex::upsert_account_from_tokens(
        "second",
        "second-window-grant",
        "second-window-refresh",
        None,
        Some(i64::MAX),
    )
    .unwrap();
    crate::auth::codex::set_default_account(&first).unwrap();
    let before_override = crate::auth::codex::get_active_account_override();
    let provider = Arc::new(WindowAccount::default());
    let mut app = crate::tui::app::tests::create_test_app();
    app.provider = provider.clone();
    app.provider_session_id = Some("old-provider-conversation".into());
    app.switch_saved_oauth_account("openai", &second);
    assert_eq!(
        crate::auth::codex::default_account_label().unwrap(),
        Some(first)
    );
    assert_eq!(
        crate::auth::codex::get_active_account_override(),
        before_override
    );
    assert_eq!(provider.oauth_account_label(), Some(second.clone()));
    assert_eq!(
        app.session.account_pins["openai"],
        crate::auth::account_pins::openai_pin(&second).unwrap()
    );
    let saved = crate::session::Session::load(&app.session.id).unwrap();
    assert_eq!(saved.account_pins, app.session.account_pins);
    assert!(app.provider_session_id.is_none());
    app.switch_saved_oauth_account("openai", "missing-window-account");
    assert_eq!(provider.oauth_account_label(), Some(second));
    assert_eq!(
        crate::auth::codex::get_active_account_override(),
        before_override
    );
}

#[test]
fn default_and_unpin_commands_preserve_other_windows_api_and_inactive_conversations() {
    let _home = TestHome::new();
    let _override = RestoreOverride(crate::auth::codex::get_active_account_override());
    let first = crate::auth::codex::upsert_account_from_tokens(
        "first",
        "command-first",
        "command-first-refresh",
        None,
        Some(i64::MAX),
    )
    .unwrap();
    let second = crate::auth::codex::upsert_account_from_tokens(
        "second",
        "command-second",
        "command-second-refresh",
        None,
        Some(i64::MAX),
    )
    .unwrap();
    let pin = crate::auth::account_pins::openai_pin(&first).unwrap();
    let before_override = crate::auth::codex::get_active_account_override();
    for (api, family) in [(false, "openai"), (true, "openai"), (false, "claude")] {
        let provider = Arc::new(WindowAccount::default());
        *provider.0.lock().unwrap() = Some(pin.clone());
        provider.1.store(api, std::sync::atomic::Ordering::Release);
        let mut app = crate::tui::app::tests::create_test_app();
        app.provider = provider.clone();
        app.session
            .account_pins
            .insert("openai".into(), pin.clone());
        app.session.account_pins.insert(
            "claude".into(),
            jcode_provider_core::AccountPin::new("inactive", Some("rt:inactive".into())),
        );
        app.session.route_api_method = Some(if api {
            "openai-api".into()
        } else {
            format!("openai-oauth@{first}")
        });
        app.provider_session_id = Some("keep-conversation".into());
        app.session.provider_session_id = app.provider_session_id.clone();
        super::auth_account_commands::execute_account_command_local(
            &mut app,
            AccountCommand::SetDefaultAccount {
                provider_id: "openai".into(),
                label: second.clone(),
            },
        );
        assert_eq!(
            crate::auth::codex::default_account_label().unwrap(),
            Some(second.clone())
        );
        assert_eq!(provider.oauth_account_pin(), Some(pin.clone()));
        assert_eq!(
            app.provider_session_id.as_deref(),
            Some("keep-conversation")
        );
        super::auth_account_commands::execute_account_command_local(
            &mut app,
            AccountCommand::Unpin {
                provider_id: family.into(),
            },
        );
        assert!(!app.session.account_pins.contains_key(family));
        if family == "openai" {
            assert!(provider.oauth_account_pin().is_none());
        } else {
            assert_eq!(provider.oauth_account_pin(), Some(pin.clone()));
        }
        if !api && family == "openai" {
            assert!(app.provider_session_id.is_none());
        } else {
            assert_eq!(
                app.provider_session_id.as_deref(),
                Some("keep-conversation")
            );
        }
        assert_eq!(
            provider.credential_mode() == jcode_provider_core::CredentialMode::ApiKey,
            api
        );
        assert_eq!(
            crate::auth::codex::get_active_account_override(),
            before_override
        );
        let saved = crate::session::Session::load(&app.session.id).unwrap();
        assert_eq!(saved.account_pins, app.session.account_pins);
        app.provider_session_id = Some("new-default-conversation".into());
        super::auth_account_commands::execute_account_command_local(
            &mut app,
            AccountCommand::Unpin {
                provider_id: family.into(),
            },
        );
        assert_eq!(
            app.provider_session_id.as_deref(),
            Some("new-default-conversation")
        );
    }
}

#[path = "auth_window_remote_tests.rs"]
mod remote_tests;

#[test]
fn stale_auth_job_cannot_restore_an_old_window_selection() {
    let _home = TestHome::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let provider = Arc::new(WindowAccount::default());
    let mut app = crate::tui::app::tests::create_test_app();
    runtime.block_on(async {
        app.provider = provider.clone();
        app.is_remote = false;
        app.trigger_provider_auth_changed(Some("openai"), false, true);
        app.apply_window_account_selection("manual-route", |_| Ok(()))
            .unwrap();
        tokio::task::yield_now().await;
        assert_eq!(
            provider.2.load(std::sync::atomic::Ordering::Acquire),
            0,
            "an older auth job must not mutate a manually selected runtime"
        );
        app.trigger_provider_auth_changed(Some("openai"), false, true);
        assert!(
            app.apply_window_account_selection("bad-route", |_| anyhow::bail!("rejected"))
                .is_err()
        );
        tokio::task::yield_now().await;
        assert_eq!(
            provider.2.load(std::sync::atomic::Ordering::Acquire),
            1,
            "a failed manual choice must not cancel valid auth work"
        );
    });
}

#[path = "auth_window_switch_ids_tests.rs"]
mod switch_ids;

#[path = "auth_window_snapshot_tests.rs"]
mod snapshots;
