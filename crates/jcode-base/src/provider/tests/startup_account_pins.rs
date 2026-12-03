use super::*;
use jcode_provider_core::{AccountPin, AccountProviderKind as Kind, AccountScope};

struct ScopedRuntime {
    inner: StubExternalRuntime,
    pin: std::sync::RwLock<Option<AccountPin>>,
}
impl ScopedRuntime {
    fn new(kind: Kind) -> Self {
        Self {
            inner: match kind {
                Kind::Claude => StubExternalRuntime::anthropic(),
                Kind::OpenAi => StubExternalRuntime::openai(),
            },
            pin: std::sync::RwLock::new(None),
        }
    }
}
#[async_trait::async_trait]
impl Provider for ScopedRuntime {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        panic!("startup construction never infers")
    }
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn model(&self) -> String {
        self.inner.model()
    }
    fn set_model(&self, model: &str) -> Result<()> {
        self.inner.set_model(model)
    }
    fn available_models(&self) -> Vec<&'static str> {
        self.inner.available_models()
    }
    fn model_routes(&self) -> Vec<ModelRoute> {
        self.inner.model_routes()
    }
    fn credential_mode(&self) -> CredentialMode {
        self.inner.credential_mode()
    }
    fn set_credential_mode(&self, mode: CredentialMode) -> Result<()> {
        self.inner.set_credential_mode(mode)
    }
    fn oauth_account_pin(&self) -> Option<AccountPin> {
        self.pin.read().unwrap().clone()
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.oauth_account_pin().map(|pin| pin.label)
    }
    fn oauth_account_scope(&self) -> AccountScope {
        AccountScope::from_pin(self.oauth_account_pin())
    }
    fn set_oauth_account(&self, label: Option<&str>) -> Result<()> {
        match label {
            Some(label) => {
                self.set_oauth_account_pin(&match Kind::from_key(self.name()).unwrap() {
                    Kind::Claude => auth::account_pins::claude_pin(label)?,
                    Kind::OpenAi => auth::account_pins::openai_pin(label)?,
                })
            }
            None => {
                *self.pin.write().unwrap() = None;
                Ok(())
            }
        }
    }
    fn set_oauth_account_pin(&self, pin: &AccountPin) -> Result<()> {
        let pin = match Kind::from_key(self.name()).unwrap() {
            Kind::Claude => auth::account_pins::normalize_claude_pin(pin)?,
            Kind::OpenAi => auth::account_pins::normalize_openai_pin(pin)?,
        };
        *self.pin.write().unwrap() = Some(pin);
        Ok(())
    }
    fn fork(&self) -> Arc<dyn Provider> {
        let fork = Self::new(Kind::from_key(self.name()).unwrap());
        fork.inner.set_model(&self.model()).unwrap();
        fork.inner
            .set_credential_mode(self.credential_mode())
            .unwrap();
        *fork.pin.write().unwrap() = self.oauth_account_pin();
        Arc::new(fork)
    }
}
struct Factories;
impl Factories {
    fn new() -> Self {
        models::reset_model_catalog_services_for_tests();
        external::register_external_provider(external::ANTHROPIC_RUNTIME, || {
            Arc::new(ScopedRuntime::new(Kind::Claude))
        });
        external::register_external_provider(external::OPENAI_RUNTIME, || {
            Arc::new(ScopedRuntime::new(Kind::OpenAi))
        });
        Self
    }
}
impl Drop for Factories {
    fn drop(&mut self) {
        models::reset_model_catalog_services_for_tests();
        register_test_external_runtimes();
    }
}
fn saved(kind: Kind, name: &str) -> String {
    match kind {
        Kind::Claude => auth::claude::upsert_account(auth::claude::AnthropicAccount {
            record_id: None,
            label: name.into(),
            access: format!("{name}-access"),
            refresh: format!("{name}-refresh"),
            expires: i64::MAX,
            email: None,
            subscription_type: Some("max".into()),
            scopes: vec![],
        })
        .unwrap(),
        Kind::OpenAi => auth::account_pins::tests::openai_account(name, name),
    }
}
fn pin(kind: Kind, label: &str) -> AccountPin {
    match kind {
        Kind::Claude => auth::account_pins::claude_pin(label),
        Kind::OpenAi => auth::account_pins::openai_pin(label),
    }
    .unwrap()
}

#[test]
fn startup_pin_constructs_its_runtime_despite_a_stale_default_override() {
    for kind in Kind::ALL {
        let _home = auth::account_pins::default_tests::Home::new();
        let runtime = enter_test_runtime();
        let _runtime = runtime.enter();
        let _factories = Factories::new();
        let label = saved(kind, "startup-selected");
        match kind {
            Kind::Claude => {
                auth::claude::set_active_account_override(Some("missing-account".into()))
            }
            Kind::OpenAi => {
                auth::codex::set_active_account_override(Some("missing-account".into()))
            }
        }
        let proof = pin(kind, &label);
        let before = std::fs::read(crate::storage::jcode_dir().unwrap().join(
            if kind == Kind::Claude {
                "auth.json"
            } else {
                "openai-auth.json"
            },
        ))
        .unwrap();
        let provider = MultiProvider::with_startup_account_pins(
            kind == Kind::OpenAi,
            &[(kind.key().into(), proof.clone())].into(),
        )
        .unwrap();
        assert!(
            kind.matches_provider(provider.name()),
            "{}",
            provider.name()
        );
        assert_eq!(provider.account_pin(kind), Some(proof));
        assert_eq!(
            std::fs::read(
                crate::storage::jcode_dir()
                    .unwrap()
                    .join(if kind == Kind::Claude {
                        "auth.json"
                    } else {
                        "openai-auth.json"
                    })
            )
            .unwrap(),
            before
        );
        assert_eq!(
            match kind {
                Kind::Claude => auth::claude::get_active_account_override(),
                Kind::OpenAi => auth::codex::get_active_account_override(),
            },
            Some("missing-account".into())
        );
    }
}

#[test]
fn explicit_startup_pin_overrides_configured_account_but_not_its_saved_default() {
    let _home = auth::account_pins::default_tests::Home::new();
    let runtime = enter_test_runtime();
    let _runtime = runtime.enter();
    let _factories = Factories::new();
    let selected = saved(Kind::Claude, "startup-selected");
    let other = saved(Kind::Claude, "configured-other");
    crate::config::Config::set_default_model(
        Some(&format!("claude-oauth@{other}:claude-sonnet-4-6")),
        Some("claude-oauth"),
    )
    .unwrap();
    let before = std::fs::read(crate::config::Config::path().unwrap()).unwrap();
    let provider = MultiProvider::with_startup_account_pins(
        false,
        &[("claude".into(), pin(Kind::Claude, &selected))].into(),
    )
    .unwrap();
    assert_eq!(
        provider.oauth_account_label().as_deref(),
        Some(selected.as_str())
    );
    assert_eq!(provider.model(), "claude-sonnet-4-6");
    assert_eq!(
        std::fs::read(crate::config::Config::path().unwrap()).unwrap(),
        before
    );
}

#[test]
fn explicit_startup_pin_is_not_replaced_by_the_fresh_session_pool() {
    let _home = auth::account_pins::default_tests::Home::new();
    let runtime = enter_test_runtime();
    let _runtime = runtime.enter();
    let _factories = Factories::new();
    let selected = saved(Kind::Claude, "startup-selected");
    let pooled = saved(Kind::Claude, "pool-other");
    let pool = auth::account_pool::AccountPool {
        members: vec![format!("claude:{pooled}")],
        ..Default::default()
    };
    pool.save().unwrap();
    models::record_provider_unavailable_for_account_label(
        "claude",
        Some(&selected),
        "OAuth usage exhausted",
    );
    let ordinary = MultiProvider::new_fast();
    assert_eq!(
        ordinary.oauth_account_label().as_deref(),
        Some(pooled.as_str()),
        "name={}, routes={:?}",
        ordinary.name(),
        ordinary
            .model_routes()
            .into_iter()
            .filter(|route| route.api_method.starts_with("claude"))
            .take(8)
            .collect::<Vec<_>>()
    );
    let provider = MultiProvider::with_startup_account_pins(
        false,
        &[("claude".into(), pin(Kind::Claude, &selected))].into(),
    )
    .unwrap();
    assert_eq!(
        provider.account_pin(Kind::Claude),
        Some(pin(Kind::Claude, &selected))
    );
    assert_eq!(provider.credential_mode(), CredentialMode::Auto);
    assert_eq!(auth::account_pool::AccountPool::load(), pool);
}

#[test]
fn captured_route_initializes_native_slot_after_daemon_starts_without_credentials() {
    for kind in Kind::ALL {
        let _home = auth::account_pins::default_tests::Home::new();
        let runtime = enter_test_runtime();
        let _runtime = runtime.enter();
        let _factories = Factories::new();
        let provider = MultiProvider::new_fast();
        let target = if kind == Kind::Claude {
            ActiveProvider::Claude
        } else {
            ActiveProvider::OpenAI
        };
        assert!(!provider.provider_slot_available(target));
        let label = saved(kind, "daemon-startup-selected");
        let pin = pin(kind, &label);
        let model = ScopedRuntime::new(kind).model();
        let selection = RouteSelection {
            model: model.clone(),
            runtime_key: if kind == Kind::Claude {
                RuntimeKey::ClaudeOAuth
            } else {
                RuntimeKey::OpenAIOAuth
            },
            api_method: format!("{}-oauth@{}", kind.key(), label),
            provider_label: kind.key().into(),
            detail: String::new(),
        };
        provider.set_account_route(&selection, &pin).unwrap();
        assert_eq!(provider.account_pin(kind), Some(pin));
        assert_eq!(provider.model(), model);
        assert_eq!(provider.credential_mode(), CredentialMode::OAuth);
    }
}
