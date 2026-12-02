use super::*;
use anyhow::Context;

struct StartupProvider {
    inner: WindowProvider,
    api: bool,
    selections: std::sync::atomic::AtomicUsize,
}
#[async_trait]
impl Provider for StartupProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        panic!("startup account tests never infer")
    }
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn model(&self) -> String {
        self.inner.model()
    }
    fn credential_mode(&self) -> jcode_provider_core::CredentialMode {
        if self.api {
            jcode_provider_core::CredentialMode::ApiKey
        } else {
            jcode_provider_core::CredentialMode::OAuth
        }
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(if self.api {
            jcode_provider_core::ResolvedCredential::ApiKey
        } else {
            jcode_provider_core::ResolvedCredential::Oauth
        })
    }
    fn account_pin(&self, kind: Kind) -> Option<AccountPin> {
        self.inner.account_pin(kind)
    }
    fn oauth_account_pin(&self) -> Option<AccountPin> {
        self.inner.oauth_account_pin()
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.inner.oauth_account_label()
    }
    fn set_account_pin(&self, kind: Kind, pin: Option<AccountPin>) -> Result<()> {
        let pin = pin.context("startup test expects a pin")?;
        let pin = match kind {
            Kind::Claude => crate::auth::account_pins::normalize_claude_pin(&pin)?,
            Kind::OpenAi => crate::auth::account_pins::normalize_openai_pin(&pin)?,
        };
        self.selections
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.inner.restore_account_pin(kind, &pin)
    }
    fn restore_account_pin(&self, kind: Kind, pin: &AccountPin) -> Result<()> {
        self.inner.restore_account_pin(kind, pin)
    }
    fn set_account_route(
        &self,
        selection: &crate::provider::RouteSelection,
        pin: &AccountPin,
    ) -> Result<()> {
        assert!(!self.api, "startup must retain explicit API billing");
        let kind =
            crate::provider::account_routes::oauth_account_family(&selection.api_method).unwrap();
        self.set_account_pin(kind, Some(pin.clone()))
    }
    fn fork(&self) -> Arc<dyn Provider> {
        panic!("startup must preserve the live provider and API conversation")
    }
}
fn provider(kind: Kind, api: bool) -> Arc<StartupProvider> {
    Arc::new(StartupProvider {
        inner: WindowProvider {
            pins: std::sync::Mutex::new(Default::default()),
            family: std::sync::Mutex::new(kind),
            model: std::sync::Mutex::new("initial".into()),
        },
        api,
        selections: std::sync::atomic::AtomicUsize::new(0),
    })
}

#[test]
fn startup_choices_merge_both_families_and_preserve_api_but_reset_changed_oauth() {
    for kind in Kind::ALL {
        for api in [false, true] {
            let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
            let _env = AccountTestEnv::new(sandbox.root());
            let old = save_window_account(kind, "startup-old", "startup-old-grant");
            let next = save_window_account(kind, "startup-new", "startup-new-grant");
            let other = if kind == Kind::Claude {
                Kind::OpenAi
            } else {
                Kind::Claude
            };
            let inactive = save_window_account(other, "startup-inactive", "startup-inactive-grant");
            let provider = provider(kind, api);
            let mut agent = Agent::new(provider.clone(), Registry::empty());
            let old = saved_pin(kind, &old);
            provider.inner.restore_account_pin(kind, &old).unwrap();
            agent.session.account_pins.insert(kind.key().into(), old);
            agent.provider_session_id = Some("keep-api-conversation".into());
            agent.session.provider_session_id = agent.provider_session_id.clone();
            let generation = agent.provider_model_selection_generation();
            let pins = [
                (kind.key().into(), saved_pin(kind, &next)),
                (other.key().into(), saved_pin(other, &inactive)),
            ]
            .into();
            agent.apply_startup_account_pins(&pins).unwrap();
            assert_eq!(agent.session.account_pins, pins);
            assert_eq!(provider.account_pin(kind), Some(pins[kind.key()].clone()));
            assert_eq!(provider.account_pin(other), Some(pins[other.key()].clone()));
            assert!(agent.user_selected_provider_model_after(generation));
            assert_eq!(
                agent.provider_session_id.as_deref(),
                api.then_some("keep-api-conversation")
            );
            assert_eq!(agent.session.provider_session_id, agent.provider_session_id);
            assert_eq!(
                provider.credential_mode() == jcode_provider_core::CredentialMode::ApiKey,
                api
            );
            assert_eq!(
                Session::load(agent.session_id()).unwrap().account_pins,
                pins
            );
            let generation = agent.provider_model_selection_generation();
            agent.provider_session_id = Some("retry-keeps-conversation".into());
            agent.session.provider_session_id = agent.provider_session_id.clone();
            agent.apply_startup_account_pins(&pins).unwrap();
            assert_eq!(agent.provider_model_selection_generation(), generation);
            assert_eq!(
                agent.provider_session_id.as_deref(),
                Some("retry-keeps-conversation")
            );
            assert_eq!(
                provider
                    .selections
                    .load(std::sync::atomic::Ordering::Acquire),
                1
            );
        }
    }
}

#[test]
fn invalid_second_startup_account_leaves_active_account_and_session_unchanged() {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _env = AccountTestEnv::new(sandbox.root());
    let label = save_window_account(Kind::Claude, "startup-valid", "startup-valid-grant");
    let removed = save_window_account(Kind::OpenAi, "startup-removed", "startup-removed-grant");
    let pin = saved_pin(Kind::OpenAi, &removed);
    crate::auth::codex::remove_account(&removed).unwrap();
    let provider = provider(Kind::Claude, false);
    let mut agent = Agent::new(provider.clone(), Registry::empty());
    let before = serde_json::to_value(&agent.session).unwrap();
    let pins = [
        ("claude".into(), saved_pin(Kind::Claude, &label)),
        ("openai".into(), pin),
    ]
    .into();
    assert!(agent.apply_startup_account_pins(&pins).is_err());
    assert_eq!(
        provider
            .selections
            .load(std::sync::atomic::Ordering::Acquire),
        0
    );
    assert!(provider.oauth_account_pin().is_none());
    assert_eq!(serde_json::to_value(&agent.session).unwrap(), before);
}

#[test]
fn inactive_startup_choice_keeps_an_unavailable_api_pin_and_conversation() {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _env = AccountTestEnv::new(sandbox.root());
    let old = save_window_account(Kind::OpenAi, "api-old", "api-old-grant");
    let inactive = save_window_account(Kind::Claude, "inactive-new", "inactive-new-grant");
    let provider = provider(Kind::OpenAi, true);
    let mut agent = Agent::new(provider.clone(), Registry::empty());
    let old_pin = saved_pin(Kind::OpenAi, &old);
    provider
        .inner
        .restore_account_pin(Kind::OpenAi, &old_pin)
        .unwrap();
    agent
        .session
        .account_pins
        .insert("openai".into(), old_pin.clone());
    agent.provider_session_id = Some("keep-existing-api".into());
    agent.session.provider_session_id = agent.provider_session_id.clone();
    crate::auth::codex::remove_account(&old).unwrap();
    let generation = agent.provider_model_selection_generation();
    let requested = [("claude".into(), saved_pin(Kind::Claude, &inactive))].into();
    agent.apply_startup_account_pins(&requested).unwrap();
    assert_eq!(agent.session.account_pins["openai"], old_pin);
    assert_eq!(provider.account_pin(Kind::OpenAi), Some(old_pin));
    assert_eq!(agent.session.account_pins["claude"], requested["claude"]);
    assert_eq!(
        provider
            .selections
            .load(std::sync::atomic::Ordering::Acquire),
        0
    );
    assert_eq!(
        agent.provider_session_id.as_deref(),
        Some("keep-existing-api")
    );
    assert_eq!(agent.session.provider_session_id, agent.provider_session_id);
    assert_eq!(
        provider.credential_mode(),
        jcode_provider_core::CredentialMode::ApiKey
    );
    assert!(agent.user_selected_provider_model_after(generation));
}
