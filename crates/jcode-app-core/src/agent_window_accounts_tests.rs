use super::*;
use jcode_provider_core::{AccountPin, AccountProviderKind as Kind};

struct WindowProvider {
    pins: std::sync::Mutex<std::collections::HashMap<String, AccountPin>>,
    family: std::sync::Mutex<Kind>,
    model: std::sync::Mutex<String>,
}
fn saved_pin(kind: Kind, label: &str) -> AccountPin {
    match kind {
        Kind::Claude => crate::auth::account_pins::claude_pin(label),
        Kind::OpenAi => crate::auth::account_pins::openai_pin(label),
    }
    .unwrap()
}
fn save_window_account(kind: Kind, label: &str, grant: &str) -> String {
    match kind {
        Kind::Claude => {
            crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
                record_id: None,
                label: label.into(),
                access: grant.into(),
                refresh: format!("{grant}-refresh"),
                expires: i64::MAX,
                email: None,
                subscription_type: None,
                scopes: vec![],
            })
        }
        Kind::OpenAi => crate::auth::codex::upsert_account(crate::auth::codex::OpenAiAccount {
            record_id: None,
            label: label.into(),
            access_token: grant.into(),
            refresh_token: format!("{grant}-refresh"),
            expires_at: Some(i64::MAX),
            account_id: Some(grant.into()),
            id_token: None,
            email: None,
        }),
    }
    .unwrap()
}
#[async_trait]
impl Provider for WindowProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        panic!("window account controls must not make provider calls")
    }
    fn name(&self) -> &str {
        match *self.family.lock().unwrap() {
            Kind::Claude => "Claude",
            Kind::OpenAi => "OpenAI",
        }
    }
    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }
    fn credential_mode(&self) -> jcode_provider_core::CredentialMode {
        jcode_provider_core::CredentialMode::OAuth
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(jcode_provider_core::ResolvedCredential::Oauth)
    }
    fn oauth_account_pin(&self) -> Option<AccountPin> {
        self.account_pin(*self.family.lock().unwrap())
    }
    fn oauth_account_label(&self) -> Option<String> {
        let kind = *self.family.lock().unwrap();
        let pin = self.account_pin(kind)?;
        let resolved = match kind {
            Kind::Claude => crate::auth::account_pins::resolve_claude(&pin),
            Kind::OpenAi => crate::auth::account_pins::resolve_openai(&pin),
        };
        match resolved {
            Ok(label) => Some(label),
            Err(_) => None,
        }
    }
    fn account_pin(&self, kind: Kind) -> Option<AccountPin> {
        self.pins.lock().unwrap().get(kind.key()).cloned()
    }
    fn restore_account_pin(&self, kind: Kind, pin: &AccountPin) -> Result<()> {
        self.pins
            .lock()
            .unwrap()
            .insert(kind.key().into(), pin.clone());
        Ok(())
    }
    fn set_model(&self, request: &str) -> Result<()> {
        let (method, model) = request.split_once(':').unwrap();
        let (method, label) = method
            .split_once('@')
            .map_or((method, None), |(method, label)| (method, Some(label)));
        let kind = match method {
            "claude-oauth" => Kind::Claude,
            "openai-oauth" => Kind::OpenAi,
            _ => anyhow::bail!("unsupported test route"),
        };
        if let Some(label) = label {
            self.pins
                .lock()
                .unwrap()
                .insert(kind.key().into(), saved_pin(kind, label));
        } else if let Some(pin) = self.account_pin(kind) {
            match kind {
                Kind::Claude => {
                    crate::auth::account_pins::load_claude(&pin)?;
                }
                Kind::OpenAi => {
                    crate::auth::account_pins::load_openai(&pin)?;
                }
            }
        }
        *self.family.lock().unwrap() = kind;
        *self.model.lock().unwrap() = model.into();
        Ok(())
    }
    fn set_route_selection(&self, selection: &crate::provider::RouteSelection) -> Result<()> {
        self.set_model(&selection.routed_model_spec())
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            pins: std::sync::Mutex::new(self.pins.lock().unwrap().clone()),
            family: std::sync::Mutex::new(*self.family.lock().unwrap()),
            model: std::sync::Mutex::new(self.model()),
        })
    }
}

fn choose_model(agent: &mut Agent, request: &str, structured: bool) -> Result<()> {
    if !structured {
        return agent.set_model(request);
    }
    let (method, model) = request.split_once(':').unwrap();
    agent.set_route_selection(&crate::provider::RouteSelection {
        model: model.into(),
        api_method: method.into(),
        runtime_key: if method.starts_with("claude-oauth") {
            jcode_provider_core::RuntimeKey::ClaudeOAuth
        } else {
            jcode_provider_core::RuntimeKey::OpenAIOAuth
        },
        provider_label: "offline test".into(),
        detail: String::new(),
    })
}

#[test]
fn generic_model_selection_restores_inactive_identity_and_explicit_replacement_wins() {
    for structured in [false, true] {
        for kind in Kind::ALL {
            let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
            let _env = AccountTestEnv::new(sandbox.root());
            let original = save_window_account(kind, "original", "original-workspace");
            let other = save_window_account(kind, "other", "other-workspace");
            let pin = saved_pin(kind, &original);
            let provider = Arc::new(WindowProvider {
                pins: std::sync::Mutex::new(Default::default()),
                family: std::sync::Mutex::new(if kind == Kind::Claude {
                    Kind::OpenAi
                } else {
                    Kind::Claude
                }),
                model: std::sync::Mutex::new("initial".into()),
            });
            let mut agent = Agent::new(provider.clone(), Registry::empty());
            agent
                .session
                .account_pins
                .insert(kind.key().into(), pin.clone());
            let method = format!("{}-oauth", kind.key());
            choose_model(
                &mut agent,
                &format!("{method}:arbitrary-future-model"),
                structured,
            )
            .unwrap();
            assert_eq!(
                agent.session.route_api_method.as_deref(),
                Some(format!("{method}@{original}").as_str())
            );
            assert_eq!(
                provider.account_pin(kind),
                Some(pin.clone()),
                "generic model selection lost the inactive family's identity"
            );
            let persisted = Session::load(&agent.session.id).unwrap();
            assert_eq!(persisted.account_pins[kind.key()].record_id, pin.record_id);
            match kind {
                Kind::Claude => {
                    crate::auth::claude::remove_account(&original).unwrap();
                }
                Kind::OpenAi => {
                    crate::auth::codex::remove_account(&original).unwrap();
                }
            }
            save_window_account(kind, &original, "replacement-workspace");
            assert!(
                choose_model(
                    &mut agent,
                    &format!("{method}:second-future-model"),
                    structured
                )
                .is_err(),
                "generic selection accepted a reused label"
            );
            assert_eq!(agent.session.account_pins[kind.key()], pin);
            choose_model(
                &mut agent,
                &format!("{method}@{other}:third-future-model"),
                structured,
            )
            .unwrap();
            assert_eq!(provider.account_pin(kind), Some(saved_pin(kind, &other)));
            assert_eq!(
                agent.session.account_pins[kind.key()],
                saved_pin(kind, &other)
            );
        }
    }
}

#[path = "agent_startup_account_tests.rs"]
mod startup;
