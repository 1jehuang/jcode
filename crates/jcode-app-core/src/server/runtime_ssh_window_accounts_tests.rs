use super::*;
use crate::provider::Provider;
use jcode_provider_core::{
    AccountPin, AccountProviderKind as Kind, CredentialMode, ResolvedCredential,
};

struct WindowProvider {
    pins: std::sync::Mutex<HashMap<String, AccountPin>>,
    api: bool,
}
#[async_trait::async_trait]
impl Provider for WindowProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        panic!("account controls must not infer")
    }
    fn name(&self) -> &str {
        "OpenAI"
    }
    fn model(&self) -> String {
        "arbitrary-future-model".into()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            pins: std::sync::Mutex::new(self.pins.lock().unwrap().clone()),
            api: self.api,
        })
    }
    fn credential_mode(&self) -> CredentialMode {
        if self.api {
            CredentialMode::ApiKey
        } else {
            CredentialMode::OAuth
        }
    }
    fn active_resolved_credential(&self) -> Option<ResolvedCredential> {
        Some(if self.api {
            ResolvedCredential::ApiKey
        } else {
            ResolvedCredential::Oauth
        })
    }
    fn oauth_account_pin(&self) -> Option<AccountPin> {
        self.account_pin(Kind::OpenAi)
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.oauth_account_pin().map(|pin| pin.label)
    }
    fn oauth_account_scope(&self) -> jcode_provider_core::AccountScope {
        jcode_provider_core::AccountScope::from_pin(self.oauth_account_pin())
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
    fn set_account_pin(&self, kind: Kind, pin: Option<AccountPin>) -> Result<()> {
        let mut pins = self.pins.lock().unwrap();
        match pin {
            Some(pin) => {
                pins.insert(kind.key().into(), pin);
            }
            None => {
                pins.remove(kind.key());
            }
        }
        Ok(())
    }
}

fn save_account(label: &str) -> String {
    crate::auth::codex::upsert_account_from_tokens(
        label,
        &format!("offline-{label}-access"),
        &format!("offline-{label}-refresh"),
        None,
        Some(i64::MAX),
    )
    .unwrap()
}

#[tokio::test]
async fn host_default_and_unpin_keep_window_identity_billing_and_other_family() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let first = save_account("first");
    let second = save_account("second");
    crate::auth::codex::set_default_account(&first).unwrap();
    let before_override = crate::auth::codex::get_active_account_override();
    let pin = crate::auth::account_pins::openai_pin(&first).unwrap();
    let inactive = AccountPin::new("historical-claude", Some("id:historical".into()));
    for api in [false, true] {
        let provider = Arc::new(WindowProvider {
            pins: std::sync::Mutex::new(HashMap::from([
                ("openai".into(), pin.clone()),
                ("claude".into(), inactive.clone()),
            ])),
            api,
        });
        let mut session = crate::session::Session::create(None, None);
        session.account_pins = provider.pins.lock().unwrap().clone().into_iter().collect();
        session.provider_session_id = Some("existing-upstream-conversation".into());
        session.model = Some(provider.model());
        session.route_api_method = Some(if api {
            "openai-api".into()
        } else {
            format!("openai-oauth@{first}")
        });
        let original_route = session.route_api_method.clone();
        let mut agent = Agent::new_with_session(
            provider.clone(),
            crate::tool::Registry::empty(),
            session,
            None,
        );
        let generation = agent.provider_model_selection_generation();
        let (_, notice) = execute(
            &mut agent,
            "ssh_account",
            &["default-account".into(), "openai".into(), second.clone()],
        )
        .await
        .unwrap();
        assert!(notice.contains("unpinned windows"));
        assert_eq!(
            crate::auth::codex::default_account_label().unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            crate::auth::codex::get_active_account_override(),
            before_override
        );
        assert_eq!(provider.oauth_account_pin(), Some(pin.clone()));
        assert_eq!(agent.session_for_split().route_api_method, original_route);
        assert_eq!(agent.provider_model_selection_generation(), generation);
        let (data, _) = execute(
            &mut agent,
            "ssh_account",
            &["unpin".into(), "openai".into()],
        )
        .await
        .unwrap();
        let reply = &data["account_unpinned"];
        assert_eq!(reply["session_id"], agent.session_id());
        assert_eq!(reply["before"]["pin"], json!(pin));
        assert!(reply["after"]["pin"].is_null());
        assert_eq!(reply["active_changed"], !api);
        assert_eq!(reply["persisted"], true);
        assert_eq!(provider.account_pin(Kind::Claude), Some(inactive.clone()));
        assert_eq!(
            provider.credential_mode(),
            if api {
                CredentialMode::ApiKey
            } else {
                CredentialMode::OAuth
            }
        );
        let saved = crate::session::Session::load(agent.session_id()).unwrap();
        assert!(!saved.account_pins.contains_key("openai"));
        assert_eq!(saved.account_pins["claude"], inactive);
        assert_eq!(saved.provider_session_id.is_some(), api);
        assert_eq!(
            saved.route_api_method,
            if api {
                original_route
            } else {
                Some("openai-oauth".into())
            }
        );
        assert_eq!(agent.user_selected_provider_model_after(generation), !api);
        let payload = data.to_string();
        assert!(!payload.contains("offline-first-access"));
        assert!(!payload.contains("offline-first-refresh"));
        let after = agent.provider_model_selection_generation();
        execute(
            &mut agent,
            "ssh_account",
            &["unpin".into(), "openai".into()],
        )
        .await
        .unwrap();
        assert_eq!(agent.provider_model_selection_generation(), after);
        assert!(
            execute(
                &mut agent,
                "ssh_account",
                &["default-account".into(), "openai".into(), "missing".into()]
            )
            .await
            .is_err()
        );
        assert_eq!(
            crate::auth::codex::default_account_label().unwrap(),
            Some(second.clone())
        );
    }
}

#[tokio::test]
async fn host_window_snapshot_distinguishes_pins_defaults_and_reused_labels_without_credentials() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let a = save_account("snapshot-pinned");
    let b = save_account("snapshot-default");
    crate::auth::codex::set_default_account(&b).unwrap();
    let pin = crate::auth::account_pins::openai_pin(&a).unwrap();
    let provider = Arc::new(WindowProvider {
        pins: std::sync::Mutex::new(HashMap::from([("openai".into(), pin.clone())])),
        api: false,
    });
    let mut session = crate::session::Session::create(None, None);
    session.account_pins.insert("openai".into(), pin.clone());
    session.route_api_method = Some(format!("openai-oauth@{a}"));
    let mut agent =
        Agent::new_with_session(provider, crate::tool::Registry::empty(), session, None);
    for stage in ["initial", "renamed", "reused"] {
        if stage == "renamed" {
            crate::auth::codex::rename_account(&a, "snapshot-renamed").unwrap();
        }
        if stage == "reused" {
            crate::auth::codex::remove_account("snapshot-renamed").unwrap();
            let replacement = save_account(&a);
            assert_ne!(
                crate::auth::account_pins::openai_pin(&replacement)
                    .unwrap()
                    .record_id,
                pin.record_id
            );
        }
        let (data, message) = execute(&mut agent, "ssh_account", &["window".into()])
            .await
            .unwrap();
        assert!(message.is_empty());
        let snapshot: crate::provider::account_routes::AccountWindowSnapshot =
            serde_json::from_value(data["account_window"].clone()).unwrap();
        assert_eq!(snapshot.session_id, agent.session_id());
        assert_eq!(
            snapshot.accounts["openai"].pin.as_ref().unwrap().record_id,
            pin.record_id
        );
        assert_eq!(
            snapshot.accounts["openai"].default_label.as_deref(),
            Some(b.as_str())
        );
        assert_eq!(
            snapshot.accounts["openai"].label.as_deref(),
            match stage {
                "initial" => Some(a.as_str()),
                "renamed" => Some("snapshot-renamed"),
                _ => None,
            }
        );
        assert_eq!(snapshot.active_label, snapshot.accounts["openai"].label);
        let payload = data.to_string();
        assert!(!payload.contains("offline-snapshot-pinned-access"));
        assert!(!payload.contains("offline-snapshot-pinned-refresh"));
        assert!(!payload.contains("offline-snapshot-default-access"));
        assert!(!payload.contains("offline-snapshot-default-refresh"));
    }
}
