use super::*;
use crate::auth::account_pins::{
    self as pins,
    tests::{TestHome, openai_account},
};
use jcode_provider_core::AccountPin;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, Ordering},
};

struct SelectedAccount {
    pin: Mutex<Option<AccountPin>>,
    mode: AtomicU8,
}
#[async_trait::async_trait]
impl Provider for SelectedAccount {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        anyhow::bail!("offline identity test never infers");
    }
    fn name(&self) -> &str {
        "OpenAI"
    }
    fn model(&self) -> String {
        "gpt-5.5".into()
    }
    fn set_model(&self, model: &str) -> Result<()> {
        anyhow::ensure!(model == "gpt-5.5", "Unsupported offline model");
        Ok(())
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            pin: Mutex::new(self.pin.lock().unwrap().clone()),
            mode: AtomicU8::new(self.mode.load(Ordering::Acquire)),
        })
    }
    fn oauth_account_pin(&self) -> Option<AccountPin> {
        self.pin.lock().unwrap().clone()
    }
    fn oauth_account_scope(&self) -> jcode_provider_core::AccountScope {
        jcode_provider_core::AccountScope::from_pin(self.oauth_account_pin())
    }
    fn oauth_account_label(&self) -> Option<String> {
        let pin = self.pin.lock().unwrap();
        let pin = pin.as_ref()?;
        Some(pins::resolve_openai(pin).unwrap_or_else(|_| pin.label.clone()))
    }
    fn set_oauth_account_pin(&self, pin: &AccountPin) -> Result<()> {
        *self.pin.lock().unwrap() = Some(pins::normalize_openai_pin(pin)?);
        Ok(())
    }
    fn set_account_pin(
        &self,
        kind: jcode_provider_core::AccountProviderKind,
        pin: Option<AccountPin>,
    ) -> Result<()> {
        if kind == jcode_provider_core::AccountProviderKind::Claude {
            anyhow::ensure!(pin.is_none(), "Inactive runtime is unavailable");
        } else {
            *self.pin.lock().unwrap() = pin;
        }
        Ok(())
    }
    fn credential_mode(&self) -> jcode_provider_core::CredentialMode {
        match self.mode.load(Ordering::Acquire) {
            0 => jcode_provider_core::CredentialMode::Auto,
            1 => jcode_provider_core::CredentialMode::OAuth,
            _ => jcode_provider_core::CredentialMode::ApiKey,
        }
    }
    fn set_credential_mode(&self, mode: jcode_provider_core::CredentialMode) -> Result<()> {
        self.mode.store(
            match mode {
                jcode_provider_core::CredentialMode::Auto => 0,
                jcode_provider_core::CredentialMode::OAuth => 1,
                jcode_provider_core::CredentialMode::ApiKey => 2,
            },
            Ordering::Release,
        );
        Ok(())
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        match self.mode.load(Ordering::Acquire) {
            0 => None,
            2 => Some(jcode_provider_core::ResolvedCredential::ApiKey),
            _ => Some(jcode_provider_core::ResolvedCredential::Oauth),
        }
    }
}

fn selected_session(label: &str) -> (SelectedAccount, Session) {
    let provider = SelectedAccount {
        pin: Mutex::new(Some(pins::openai_pin(label).unwrap())),
        mode: AtomicU8::new(1),
    };
    let route = format!("openai-oauth@{label}");
    let mut session = Session::create_with_id("account_route_identity".into(), None, None);
    session.provider_key = Some(route.clone());
    session.model = Some(format!("{route}:gpt-5.5"));
    session.route_api_method = Some(route);
    record_account_pin(&provider, &mut session);
    (provider, session)
}

#[test]
fn restored_route_and_qualified_model_follow_the_same_identity_after_rename() {
    let _home = TestHome::new();
    let label = openai_account("original", "original-workspace");
    let (provider, mut session) = selected_session(&label);
    let id = session.account_pins["openai"].record_id.clone();
    let mut store = crate::auth::codex::load_auth_file().unwrap();
    store.openai_accounts[0].label = "openai-panda".into();
    crate::auth::codex::save_auth_file(&store).unwrap();
    assert!(ensure_account_identity(&provider, &session).unwrap());
    restore_account_pin_route(&mut session).unwrap();
    assert_eq!(
        session.route_api_method.as_deref(),
        Some("openai-oauth@openai-panda")
    );
    assert_eq!(session.provider_key, session.route_api_method);
    assert_eq!(
        session.model.as_deref(),
        Some("openai-oauth@openai-panda:gpt-5.5")
    );
    apply_restored_account_pin(&provider, &mut session).unwrap();
    assert_eq!(session.account_pins["openai"].record_id, id);
    assert!(ensure_account_identity(&provider, &session).unwrap());
}

#[test]
fn replaced_or_mismatched_identity_blocks_until_explicit_selection_updates_the_pin() {
    let _home = TestHome::new();
    let first = openai_account("first", "first-workspace");
    let other = openai_account("other", "other-workspace");
    let (provider, mut session) = selected_session(&first);
    let mut mismatched = session.clone();
    mismatched
        .account_pins
        .insert("openai".into(), pins::openai_pin(&other).unwrap());
    assert!(ensure_account_identity(&provider, &mismatched).is_err());
    crate::auth::codex::remove_account(&first).unwrap();
    let replacement = openai_account(&first, "replacement-workspace");
    let mut store = crate::auth::codex::load_auth_file().unwrap();
    store
        .openai_accounts
        .iter_mut()
        .find(|account| account.label == replacement)
        .unwrap()
        .label = first.clone();
    crate::auth::codex::save_auth_file(&store).unwrap();
    assert!(restore_account_pin_route(&mut session).is_err());
    assert!(ensure_account_identity(&provider, &session).is_err());
    provider
        .set_oauth_account_pin(&pins::openai_pin(&first).unwrap())
        .unwrap();
    record_account_pin(&provider, &mut session);
    assert!(ensure_account_identity(&provider, &session).unwrap());
    assert_eq!(
        session.account_pins["openai"].identity.as_deref(),
        Some("id:replacement-workspace")
    );
}

#[test]
fn explicit_api_route_keeps_inactive_identity_without_requiring_its_removed_account() {
    let _home = TestHome::new();
    let label = openai_account("first", "first-workspace");
    let (provider, mut session) = selected_session(&label);
    let pins = session.account_pins.clone();
    crate::auth::codex::remove_account(&label).unwrap();
    provider.mode.store(2, Ordering::Release);
    session.route_api_method = Some("openai-api".into());
    session.model = Some("gpt-5.5".into());
    restore_account_pin_route(&mut session).unwrap();
    apply_restored_account_pin(&provider, &mut session).unwrap();
    record_account_pin(&provider, &mut session);
    assert!(!ensure_account_identity(&provider, &session).unwrap());
    assert!(provider.oauth_account_pin().is_some());
    assert!(provider.oauth_account_label().is_some());
    assert!(observed_oauth_account_route(&provider).is_none());
    assert_eq!(session.account_pins, pins);
    assert_eq!(
        provider.active_resolved_credential(),
        Some(jcode_provider_core::ResolvedCredential::ApiKey)
    );
}

#[test]
fn same_local_record_enrichment_does_not_break_the_session_identity_guard() {
    let _home = TestHome::new();
    let label = crate::auth::codex::upsert_account(crate::auth::codex::OpenAiAccount {
        record_id: None,
        label: "unknown".into(),
        access_token: "access".into(),
        refresh_token: "refresh".into(),
        id_token: None,
        account_id: None,
        email: None,
        expires_at: Some(i64::MAX),
    })
    .unwrap();
    let (provider, session) = selected_session(&label);
    let original = session.account_pins["openai"].clone();
    crate::auth::codex::update_account_profile(&label, Some("hydrated@example.test".into()))
        .unwrap();
    provider.set_oauth_account_pin(&original).unwrap();
    assert_ne!(
        provider.oauth_account_pin().unwrap().identity,
        original.identity
    );
    assert!(ensure_account_identity(&provider, &session).unwrap());
}

#[test]
fn shared_fork_retains_strong_identity_and_api_mode_even_after_the_account_is_removed() {
    let _home = TestHome::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    for target in [
        crate::provider::ActiveProvider::OpenAI,
        crate::provider::ActiveProvider::Claude,
    ] {
        let label = openai_account("retained", "retained-workspace");
        let (runtime, mut session) = selected_session(&label);
        let original = runtime.oauth_account_pin();
        runtime.mode.store(2, Ordering::Release);
        let provider = crate::provider::MultiProvider::new_fast();
        let slot = if target == crate::provider::ActiveProvider::OpenAI {
            &provider.openai
        } else {
            &provider.anthropic
        };
        *slot.write().unwrap() = Some(Arc::new(runtime));
        provider.set_active_provider(target);
        crate::auth::codex::remove_account(&label).unwrap();
        let fork = provider.fork();
        assert_eq!(
            fork.credential_mode(),
            jcode_provider_core::CredentialMode::ApiKey
        );
        assert_eq!(fork.oauth_account_pin(), original);
        assert_eq!(
            fork.active_resolved_credential(),
            Some(jcode_provider_core::ResolvedCredential::ApiKey)
        );
        assert!(fork.oauth_account_label().is_none());
        session.route_api_method = Some("openai-api".into());
        assert!(!ensure_account_identity(fork.as_ref(), &session).unwrap());
    }
}

#[test]
fn shared_auto_binding_keeps_the_existing_pin_and_never_adopts_a_reused_label() {
    let _home = TestHome::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    for target in [
        crate::provider::ActiveProvider::OpenAI,
        crate::provider::ActiveProvider::Claude,
    ] {
        let selected = openai_account("selected", "selected-workspace");
        let other = openai_account("other", "other-workspace");
        let (runtime, session) = selected_session(&selected);
        let original = runtime.oauth_account_pin();
        runtime.mode.store(0, Ordering::Release);
        let provider = crate::provider::MultiProvider::new_fast();
        let slot = if target == crate::provider::ActiveProvider::OpenAI {
            &provider.openai
        } else {
            &provider.anthropic
        };
        *slot.write().unwrap() = Some(Arc::new(runtime));
        provider.set_active_provider(target);
        crate::auth::codex::set_active_account(&other).unwrap();
        provider.bind_auto_account_for_request(target).unwrap();
        assert_eq!(
            provider.credential_mode(),
            jcode_provider_core::CredentialMode::OAuth
        );
        assert_eq!(provider.oauth_account_pin(), original);
        crate::auth::codex::remove_account(&selected).unwrap();
        let mut store = crate::auth::codex::load_auth_file().unwrap();
        store
            .openai_accounts
            .iter_mut()
            .find(|account| account.label == other)
            .unwrap()
            .label = selected.clone();
        crate::auth::codex::save_auth_file(&store).unwrap();
        let fork = provider.fork();
        assert_eq!(
            fork.oauth_account_pin(),
            original,
            "fork must not rebuild a pin from a reused label"
        );
        assert!(ensure_account_identity(fork.as_ref(), &session).is_err());
    }
}

#[test]
fn rename_updates_active_and_inactive_identity_metadata_without_switching_billing() {
    let _home = TestHome::new();
    let label = openai_account("rename-original", "original-workspace");
    let (provider, mut session) = selected_session(&label);
    let renamed = pins::rename_saved_account("openai", &label, "Work  Account").unwrap();
    follow_account_rename(&provider, &mut session, "openai", &label, &renamed).unwrap();
    assert_eq!(
        session.route_api_method.as_deref(),
        Some("openai-oauth@Work  Account")
    );
    assert_eq!(
        session.model.as_deref(),
        Some("openai-oauth@Work  Account:gpt-5.5")
    );
    assert_eq!(session.account_pins["openai"], renamed);
    assert!(ensure_account_identity(&provider, &session).unwrap());
    provider.mode.store(2, Ordering::Release);
    session.route_api_method = Some("openai-api".into());
    session.model = Some("platform-model".into());
    let next = pins::rename_saved_account("openai", "Work  Account", "New Work").unwrap();
    follow_account_rename(&provider, &mut session, "openai", "Work  Account", &next).unwrap();
    assert_eq!(session.route_api_method.as_deref(), Some("openai-api"));
    assert_eq!(session.model.as_deref(), Some("platform-model"));
    assert_eq!(session.account_pins["openai"], next);
    assert_eq!(
        provider.credential_mode(),
        jcode_provider_core::CredentialMode::ApiKey
    );
}

#[test]
fn renaming_another_or_replaced_row_does_not_adopt_it_as_the_session_account() {
    let _home = TestHome::new();
    let original = openai_account("original", "original-workspace");
    let other = openai_account("other", "other-workspace");
    let (provider, mut session) = selected_session(&original);
    let expected = session.account_pins.clone();
    let route = session.route_api_method.clone();
    let renamed = pins::rename_saved_account("openai", &other, "Other Account").unwrap();
    follow_account_rename(&provider, &mut session, "openai", &other, &renamed).unwrap();
    assert_eq!(session.account_pins, expected);
    assert_eq!(session.route_api_method, route);
    crate::auth::codex::remove_account(&original).unwrap();
    let replacement = openai_account("replacement", "foreign-workspace");
    let mut auth = crate::auth::codex::load_auth_file().unwrap();
    auth.openai_accounts
        .iter_mut()
        .find(|account| account.label == replacement)
        .unwrap()
        .label = original.clone();
    crate::auth::codex::save_auth_file(&auth).unwrap();
    let renamed = pins::rename_saved_account("openai", &original, "Foreign Account").unwrap();
    follow_account_rename(&provider, &mut session, "openai", &original, &renamed).unwrap();
    assert_eq!(session.account_pins, expected);
    assert_eq!(session.route_api_method, route);
    assert!(ensure_account_identity(&provider, &session).is_err());
}

#[test]
fn unpin_persists_a_default_follower_without_changing_shared_default() {
    let _home = TestHome::new();
    let a = openai_account("a", "a-workspace");
    let b = openai_account("b", "b-workspace");
    crate::auth::codex::set_default_account(&b).unwrap();
    let (provider, mut session) = selected_session(&a);
    assert!(
        unpin_account(
            &provider,
            &mut session,
            jcode_provider_core::AccountProviderKind::OpenAi
        )
        .unwrap()
    );
    assert!(provider.oauth_account_pin().is_none());
    assert!(session.account_pins.is_empty());
    assert_eq!(session.route_api_method.as_deref(), Some("openai-oauth"));
    assert_eq!(session.provider_key.as_deref(), Some("openai-oauth"));
    assert_eq!(session.model.as_deref(), Some("openai-oauth:gpt-5.5"));
    assert_eq!(
        crate::auth::codex::default_account_label().unwrap(),
        Some(b)
    );
    session.save().unwrap();
    let encoded = Session::load(&session.id).unwrap();
    assert!(encoded.account_pins.is_empty());
    assert_eq!(encoded.route_api_method.as_deref(), Some("openai-oauth"));
}

#[test]
fn inactive_and_api_unpin_preserve_current_model_and_billing_route() {
    let _home = TestHome::new();
    let label = openai_account("a", "a-workspace");
    let (provider, mut session) = selected_session(&label);
    session.account_pins.insert(
        "claude".into(),
        AccountPin::new("missing-inactive", Some("id:old".into())),
    );
    assert!(
        !unpin_account(
            &provider,
            &mut session,
            jcode_provider_core::AccountProviderKind::Claude
        )
        .unwrap()
    );
    assert!(provider.oauth_account_pin().is_some());
    assert!(session.account_pins.contains_key("openai"));
    assert!(!session.account_pins.contains_key("claude"));
    provider
        .set_credential_mode(jcode_provider_core::CredentialMode::ApiKey)
        .unwrap();
    session.route_api_method = Some("openai-api".into());
    session.provider_key = Some("openai-api".into());
    session.model = Some("gpt-5.5".into());
    assert!(
        !unpin_account(
            &provider,
            &mut session,
            jcode_provider_core::AccountProviderKind::OpenAi
        )
        .unwrap()
    );
    assert_eq!(
        provider.credential_mode(),
        jcode_provider_core::CredentialMode::ApiKey
    );
    assert_eq!(session.route_api_method.as_deref(), Some("openai-api"));
    assert_eq!(session.provider_key.as_deref(), Some("openai-api"));
    assert_eq!(session.model.as_deref(), Some("gpt-5.5"));
    assert!(session.account_pins.is_empty());
}

#[test]
fn shared_auto_default_stays_a_follower_when_it_selects_subscription_billing() {
    let _home = crate::auth::account_pins::default_tests::Home::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let first = openai_account("legacy", "legacy-workspace");
    let second = openai_account("shared", "shared-workspace");
    crate::auth::codex::set_active_account(&first).unwrap();
    crate::auth::codex::set_default_account(&second).unwrap();
    let provider = crate::provider::MultiProvider::new_fast();
    let original = Arc::new(SelectedAccount {
        pin: Mutex::new(None),
        mode: AtomicU8::new(0),
    });
    *provider.openai.write().unwrap() = Some(original.clone());
    provider.set_active_provider(crate::provider::ActiveProvider::OpenAI);
    provider
        .bind_auto_account_for_request(crate::provider::ActiveProvider::OpenAI)
        .unwrap();
    assert_eq!(
        provider.credential_mode(),
        jcode_provider_core::CredentialMode::OAuth
    );
    assert_eq!(
        provider.openai_provider().unwrap().oauth_account_scope(),
        jcode_provider_core::AccountScope::Default
    );
    assert_eq!(
        original.credential_mode(),
        jcode_provider_core::CredentialMode::Auto
    );
    assert!(provider.oauth_account_pin().is_none());
    assert_eq!(
        provider.oauth_account_scope(),
        jcode_provider_core::AccountScope::Default
    );
    assert!(
        observed_oauth_account_route(&provider).is_none(),
        "following a default must not persist a qualified account route"
    );
    assert_eq!(
        provider.request_account_for_provider(crate::provider::ActiveProvider::OpenAI),
        Some(second.clone())
    );
    assert_eq!(
        provider.fork_model_switch_request(crate::provider::ActiveProvider::OpenAI, "gpt-5.5"),
        "openai-oauth:gpt-5.5"
    );
    assert_eq!(
        crate::auth::codex::get_active_account_override(),
        Some(first)
    );
    assert_eq!(
        crate::auth::codex::default_account_label().unwrap(),
        Some(second)
    );
}

#[derive(Clone)]
struct ExternalDefaultRequest {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    fail: bool,
}
#[async_trait::async_trait]
impl Provider for ExternalDefaultRequest {
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        if self.fail {
            anyhow::bail!("429 external grant rate limit");
        }
        Ok(Box::pin(futures::stream::empty()))
    }
    fn name(&self) -> &str {
        "Claude"
    }
    fn model(&self) -> String {
        "claude-sonnet-4-6".into()
    }
    fn credential_mode(&self) -> jcode_provider_core::CredentialMode {
        jcode_provider_core::CredentialMode::OAuth
    }
    fn oauth_account_scope(&self) -> jcode_provider_core::AccountScope {
        jcode_provider_core::AccountScope::Default
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(jcode_provider_core::ResolvedCredential::Oauth)
    }
}

#[tokio::test]
async fn external_default_request_neither_reads_nor_poisons_a_saved_accounts_cooldown() {
    let _home = crate::auth::account_pins::default_tests::Home::new();
    let saved = crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
        record_id: None,
        label: "saved".into(),
        access: "saved-cooldown-control".into(),
        refresh: "saved-cooldown-control-refresh".into(),
        expires: i64::MAX,
        email: None,
        subscription_type: Some("max".into()),
        scopes: vec!["user:inference".into()],
    })
    .unwrap();
    crate::auth::claude::set_active_account(&saved).unwrap();
    let path = std::path::PathBuf::from(jcode_env::var_os("CLAUDE_CONFIG_DIR").unwrap())
        .join(".credentials.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::json!({"claudeAiOauth": {
        "accessToken": "external-cooldown-control", "refreshToken": "external-cooldown-control-refresh",
        "expiresAt": chrono::Utc::now().timestamp_millis()+3_600_000, "scopes": ["user:inference"]
    }}).to_string()).unwrap();
    crate::config::Config::allow_external_auth_source_for_path(
        crate::auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &path,
    )
    .unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = crate::provider::MultiProvider::new_fast();
    provider.set_active_provider(crate::provider::ActiveProvider::Claude);
    *provider.anthropic.write().unwrap() = Some(Arc::new(ExternalDefaultRequest {
        calls: calls.clone(),
        fail: false,
    }));
    crate::provider::models::record_provider_unavailable_for_account_label(
        "claude",
        Some(&saved),
        "saved grant cooldown",
    );
    assert!(
        provider.complete(&[], &[], "offline", None).await.is_ok(),
        "an approved external grant inherited the saved default's cooldown"
    );
    assert_eq!(calls.load(Ordering::Acquire), 1);
    assert!(
        crate::provider::models::provider_unavailability_detail_for_account_label(
            "claude",
            Some(&saved)
        )
        .unwrap()
        .contains("saved grant cooldown")
    );
    crate::provider::models::clear_claude_provider_unavailability_for_account_label(Some(&saved));
    *provider.anthropic.write().unwrap() = Some(Arc::new(ExternalDefaultRequest {
        calls: calls.clone(),
        fail: true,
    }));
    assert!(provider.complete(&[], &[], "offline", None).await.is_err());
    assert_eq!(calls.load(Ordering::Acquire), 2);
    assert!(
        crate::provider::models::provider_unavailability_detail_for_account_label(
            "claude",
            Some(&saved)
        )
        .is_none(),
        "external failure poisoned a saved login"
    );
    let scope = provider
        .default_credential_cooldown_scope(crate::provider::ActiveProvider::Claude)
        .unwrap()
        .unwrap();
    assert!(
        crate::provider::models::provider_unavailability_detail_for_account_label(
            "claude",
            Some(&scope)
        )
        .is_some()
    );
    crate::provider::models::clear_claude_provider_unavailability_for_account_label(Some(&scope));
}

#[test]
fn unpin_unknown_auto_resets_its_oauth_identity_but_repeated_default_unpin_is_idle() {
    let _home = TestHome::new();
    let label = openai_account("selected", "unpin-auto-workspace");
    let (provider, mut session) = selected_session(&label);
    provider.mode.store(0, Ordering::Release);
    assert!(
        unpin_account(
            &provider,
            &mut session,
            jcode_provider_core::AccountProviderKind::OpenAi
        )
        .unwrap()
    );
    assert_eq!(session.route_api_method.as_deref(), Some("openai-oauth"));
    assert!(provider.oauth_account_pin().is_none());
    assert!(
        !unpin_account(
            &provider,
            &mut session,
            jcode_provider_core::AccountProviderKind::OpenAi
        )
        .unwrap()
    );
}

#[test]
fn captured_account_route_keeps_identity_across_rename_and_rejects_reuse_or_bad_model() {
    let _home = crate::auth::account_pins::default_tests::Home::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    for rename in [false, true] {
        let original = openai_account("original", "captured-original");
        let target = openai_account("target", "captured-target");
        let (source, _) = selected_session(&original);
        let source = Arc::new(source);
        let provider = crate::provider::MultiProvider::new_fast();
        *provider.openai.write().unwrap() = Some(source.clone());
        provider.set_active_provider(crate::provider::ActiveProvider::OpenAI);
        let pin = pins::openai_pin(&target).unwrap();
        let route = crate::provider::RouteSelection {
            model: "unsupported-model".into(),
            api_method: format!("openai-oauth@{target}"),
            runtime_key: jcode_provider_core::RuntimeKey::OpenAIOAuth,
            provider_label: "OpenAI".into(),
            detail: String::new(),
        };
        assert!(provider.set_account_route(&route, &pin).is_err());
        assert_eq!(provider.oauth_account_pin(), source.oauth_account_pin());
        let mut route = route;
        route.model = "gpt-5.5".into();
        if rename {
            crate::auth::codex::rename_account(&target, "openai-renamed-captured").unwrap();
            provider.set_account_route(&route, &pin).unwrap();
            assert_eq!(
                provider.oauth_account_label().as_deref(),
                Some("openai-renamed-captured")
            );
            assert_eq!(
                provider.oauth_account_pin().unwrap().record_id,
                pin.record_id
            );
        } else {
            crate::auth::codex::remove_account(&target).unwrap();
            openai_account(&target, "replacement-captured-target");
            assert!(provider.set_account_route(&route, &pin).is_err());
            assert_eq!(provider.oauth_account_pin(), source.oauth_account_pin());
        }
    }
}
