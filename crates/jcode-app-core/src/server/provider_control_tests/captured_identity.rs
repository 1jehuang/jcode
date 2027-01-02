use super::*;
use jcode_provider_core::{
    AccountPin, AccountProviderKind as Kind, CredentialMode, ResolvedCredential, RuntimeKey,
};

struct CapturedProvider {
    kind: Kind,
    pin: StdMutex<Option<AccountPin>>,
    serving: Option<String>,
}
fn normalize(kind: Kind, pin: &AccountPin) -> anyhow::Result<AccountPin> {
    match kind {
        Kind::Claude => crate::auth::account_pins::normalize_claude_pin(pin),
        Kind::OpenAi => crate::auth::account_pins::normalize_openai_pin(pin),
    }
}
fn saved(kind: Kind, label: &str) -> AccountPin {
    let label = match kind {
        Kind::Claude => {
            crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
                record_id: None,
                label: label.into(),
                access: format!("offline-{label}"),
                refresh: format!("offline-{label}-refresh"),
                expires: i64::MAX,
                email: None,
                subscription_type: None,
                scopes: vec![],
            })
        }
        Kind::OpenAi => crate::auth::codex::upsert_account(crate::auth::codex::OpenAiAccount {
            record_id: None,
            label: label.into(),
            access_token: format!("offline-{label}"),
            refresh_token: format!("offline-{label}-refresh"),
            expires_at: Some(i64::MAX),
            account_id: Some(format!("workspace-{label}")),
            id_token: None,
            email: None,
        }),
    }
    .unwrap();
    match kind {
        Kind::Claude => crate::auth::account_pins::claude_pin(&label),
        Kind::OpenAi => crate::auth::account_pins::openai_pin(&label),
    }
    .unwrap()
}
fn route(kind: Kind, label: &str) -> RouteSelection {
    RouteSelection {
        model: "arbitrary-future-model".into(),
        api_method: format!("{}-oauth@{label}", kind.key()),
        runtime_key: match kind {
            Kind::Claude => RuntimeKey::ClaudeOAuth,
            Kind::OpenAi => RuntimeKey::OpenAIOAuth,
        },
        provider_label: kind.key().into(),
        detail: String::new(),
    }
}
#[async_trait]
impl Provider for CapturedProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        panic!("account controls must not infer")
    }
    fn name(&self) -> &str {
        self.kind.key()
    }
    fn model(&self) -> String {
        "arbitrary-future-model".into()
    }
    fn credential_mode(&self) -> CredentialMode {
        CredentialMode::OAuth
    }
    fn active_resolved_credential(&self) -> Option<ResolvedCredential> {
        Some(ResolvedCredential::Oauth)
    }
    fn oauth_account_pin(&self) -> Option<AccountPin> {
        self.pin.lock().unwrap().clone()
    }
    fn oauth_account_scope(&self) -> jcode_provider_core::AccountScope {
        jcode_provider_core::AccountScope::from_pin(self.oauth_account_pin())
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.oauth_account_pin().map(|pin| pin.label)
    }
    fn serving_oauth_account_label(&self) -> Option<String> {
        self.oauth_account_label().or_else(|| self.serving.clone())
    }
    fn set_account_route(
        &self,
        selection: &RouteSelection,
        pin: &AccountPin,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            selection.account_label() == Some(pin.label.as_str()),
            "mismatched captured selector"
        );
        let resolved = normalize(self.kind, pin)?;
        *self.pin.lock().unwrap() = Some(resolved);
        Ok(())
    }
    fn set_route_selection(&self, selection: &RouteSelection) -> anyhow::Result<()> {
        let label = selection
            .account_label()
            .ok_or_else(|| anyhow::anyhow!("account required"))?;
        let pin = match self.kind {
            Kind::Claude => crate::auth::account_pins::claude_pin(label),
            Kind::OpenAi => crate::auth::account_pins::openai_pin(label),
        }?;
        self.set_account_route(selection, &pin)
    }
    fn set_model(&self, model: &str) -> anyhow::Result<()> {
        let (method, _) = model.split_once(':').unwrap();
        let (_, label) = method.split_once('@').unwrap();
        self.set_route_selection(&route(self.kind, label))
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            kind: self.kind,
            pin: StdMutex::new(self.oauth_account_pin()),
            serving: self.serving.clone(),
        })
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn queued_account_choices_follow_captured_identity_and_reject_removed_or_reused_labels() {
    let _home = EnvGuard::save(&["JCODE_GLOBAL_HOME"]);
    // An earlier test's process-wide selection can carry a numbered label that
    // this home assigns to the target, and a rename then moves it.
    crate::auth::claude::set_active_account_override(None);
    crate::auth::codex::set_active_account_override(None);
    for kind in Kind::ALL {
        for operation in ["switch", "model", "route"] {
            for change in ["rename", "remove", "reuse"] {
                let suffix = format!("{}-{operation}-{change}", kind.key());
                let initial = saved(kind, &format!("initial-{suffix}"));
                let target = saved(kind, &format!("target-{suffix}"));
                crate::auth::account_pins::set_default_saved_account(kind, &initial.label).unwrap();
                let before_override = match kind {
                    Kind::Claude => crate::auth::claude::get_active_account_override(),
                    Kind::OpenAi => crate::auth::codex::get_active_account_override(),
                };
                let provider = Arc::new(CapturedProvider {
                    kind,
                    pin: StdMutex::new(Some(initial.clone())),
                    serving: None,
                });
                let mut session = crate::session::Session::create(None, None);
                session.model = Some(provider.model());
                session.route_api_method = Some(route(kind, &initial.label).api_method);
                session
                    .account_pins
                    .insert(kind.key().into(), initial.clone());
                let agent = Arc::new(Mutex::new(Agent::new_with_session(
                    provider.clone(),
                    Registry::empty(),
                    session,
                    None,
                )));
                let held = agent.lock().await;
                let (tx, mut rx) = mpsc::unbounded_channel();
                tokio::time::timeout(std::time::Duration::from_millis(100), async {
                    match operation {
                        "switch" => match kind {
                            Kind::Claude => {
                                handle_switch_anthropic_account(
                                    921,
                                    target.label.clone(),
                                    &agent,
                                    &tx,
                                )
                                .await
                            }
                            Kind::OpenAi => {
                                handle_switch_openai_account(921, target.label.clone(), &agent, &tx)
                                    .await
                            }
                        },
                        "model" => {
                            handle_set_model(
                                921,
                                route(kind, &target.label).routed_model_spec(),
                                &agent,
                                &tx,
                            )
                            .await
                        }
                        _ => {
                            super::super::routes::handle_set_route(
                                921,
                                route(kind, &target.label),
                                false,
                                &agent,
                                &tx,
                            )
                            .await
                        }
                    }
                })
                .await
                .unwrap();
                assert!(
                    rx.try_recv().is_err(),
                    "a busy session must not acknowledge before selection"
                );
                let renamed = format!("renamed-{suffix}");
                match (kind, change) {
                    (Kind::Claude, "rename") => {
                        crate::auth::claude::rename_account(&target.label, &renamed).unwrap();
                    }
                    (Kind::OpenAi, "rename") => {
                        crate::auth::codex::rename_account(&target.label, &renamed).unwrap();
                    }
                    (Kind::Claude, _) => {
                        crate::auth::claude::remove_account(&target.label).unwrap()
                    }
                    (Kind::OpenAi, _) => crate::auth::codex::remove_account(&target.label).unwrap(),
                }
                if change == "reuse" {
                    let replacement = saved(kind, &target.label);
                    assert_ne!(replacement.record_id, target.record_id);
                }
                drop(held);
                let error = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    loop {
                        if let Some(ServerEvent::ModelChanged { id: 921, error, .. }) =
                            rx.recv().await
                        {
                            break error;
                        }
                    }
                })
                .await
                .unwrap();
                assert_eq!(error.is_none(), change == "rename", "{suffix}: {error:?}");
                let actual = provider.oauth_account_pin().unwrap();
                let expected = if change == "rename" {
                    &target
                } else {
                    &initial
                };
                assert_eq!(actual.record_id, expected.record_id, "{suffix}");
                assert_eq!(
                    actual.label,
                    if change == "rename" {
                        &renamed
                    } else {
                        &initial.label
                    }
                    .as_str()
                );
                let guard = agent.lock().await;
                assert_eq!(
                    guard.session_for_split().account_pins[kind.key()].record_id,
                    expected.record_id
                );
                let default = match kind {
                    Kind::Claude => crate::auth::claude::default_account_label(),
                    Kind::OpenAi => crate::auth::codex::default_account_label(),
                }
                .unwrap();
                assert_eq!(default.as_deref(), Some(initial.label.as_str()));
                assert_eq!(
                    match kind {
                        Kind::Claude => crate::auth::claude::get_active_account_override(),
                        Kind::OpenAi => crate::auth::codex::get_active_account_override(),
                    },
                    before_override
                );
            }
        }
    }
}

struct OverrideGuard(Kind, Option<String>);
impl Drop for OverrideGuard {
    fn drop(&mut self) {
        match self.0 {
            Kind::Claude => crate::auth::claude::set_active_account_override(self.1.take()),
            Kind::OpenAi => crate::auth::codex::set_active_account_override(self.1.take()),
        }
    }
}

async fn queued_pool_route(kind: Kind, change: &str, automatic: bool, accepted: bool) {
    let suffix = format!("{}-{change}-{automatic}", kind.key());
    let initial = saved(kind, &format!("pool-source-{suffix}"));
    let target = saved(kind, &format!("pool-target-{suffix}"));
    crate::auth::account_pins::set_default_saved_account(kind, &initial.label).unwrap();
    let before_override = match kind {
        Kind::Claude => crate::auth::claude::get_active_account_override(),
        Kind::OpenAi => crate::auth::codex::get_active_account_override(),
    };
    let source_key = crate::auth::account_pool::account_key(kind.key(), Some(&initial.label));
    let target_key = crate::auth::account_pool::account_key(kind.key(), Some(&target.label));
    crate::auth::account_pool::AccountPool {
        members: vec![source_key.clone(), target_key.clone()],
        ..Default::default()
    }
    .save()
    .unwrap();
    let mut config = crate::config::Config::load();
    config.provider.cross_provider_failover = crate::config::CrossProviderFailoverMode::Countdown;
    config.save().unwrap();
    let mut selection = route(kind, &target.label);
    selection.model = match kind {
        Kind::Claude => "claude-sonnet-4-6",
        Kind::OpenAi => "gpt-6.1-sol",
    }
    .into();
    let target_spec = selection.routed_model_spec();
    assert!(crate::provider::MultiProvider::is_failover_route_pool_approved(&target_spec));
    let provider = Arc::new(CapturedProvider {
        kind,
        pin: StdMutex::new(Some(initial.clone())),
        serving: None,
    });
    let mut session = crate::session::Session::create(None, None);
    session.model = Some(provider.model());
    session.route_api_method = Some(route(kind, &initial.label).api_method);
    session
        .account_pins
        .insert(kind.key().into(), initial.clone());
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        provider.clone(),
        Registry::empty(),
        session,
        None,
    )));
    let held = agent.lock().await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::time::timeout(
        std::time::Duration::from_millis(100),
        super::super::routes::handle_set_route(937, selection, automatic, &agent, &tx),
    )
    .await
    .unwrap();
    assert!(rx.try_recv().is_err(), "busy route must wait for the Agent");
    let renamed = format!("renamed-{suffix}");
    match (kind, change) {
        (Kind::Claude, "removed") => crate::auth::claude::remove_account(&target.label),
        (Kind::OpenAi, "removed") => crate::auth::codex::remove_account(&target.label),
        (Kind::Claude, _) => crate::auth::claude::rename_account(&target.label, &renamed),
        (Kind::OpenAi, _) => crate::auth::codex::rename_account(&target.label, &renamed),
    }
    .unwrap();
    if matches!(change, "excluded" | "removed") {
        let replacement = saved(kind, &target.label);
        assert_ne!(replacement.record_id, target.record_id);
        let mut pool = crate::auth::account_pool::AccountPool::load();
        pool.members.push(target_key);
        if change == "excluded" {
            pool.excluded.push(crate::auth::account_pool::account_key(
                kind.key(),
                Some(&renamed),
            ));
        }
        pool.save().unwrap();
        assert!(
            crate::provider::MultiProvider::is_failover_route_pool_approved(&target_spec),
            "the reused label must be eligible to exercise the bypass"
        );
    }
    if change == "disabled" {
        config.provider.cross_provider_failover = crate::config::CrossProviderFailoverMode::Manual;
        config.save().unwrap();
    }
    if change == "source-excluded" {
        let mut pool = crate::auth::account_pool::AccountPool::load();
        pool.excluded.push(source_key);
        pool.save().unwrap();
    }
    drop(held);
    let error = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Some(ServerEvent::ModelChanged { id: 937, error, .. }) = rx.recv().await {
                break error;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(error.is_none(), accepted, "{suffix}: {error:?}");
    let expected = if accepted { &target } else { &initial };
    let actual = provider.oauth_account_pin().unwrap();
    assert_eq!(actual.record_id, expected.record_id, "{suffix}");
    assert_eq!(
        actual.label,
        if accepted { &renamed } else { &initial.label }.as_str()
    );
    let guard = agent.lock().await;
    assert_eq!(
        guard.session_for_split().account_pins[kind.key()].record_id,
        expected.record_id
    );
    assert_eq!(
        guard.session_for_split().route_api_method.as_deref(),
        Some(
            route(kind, if accepted { &renamed } else { &initial.label })
                .api_method
                .as_str()
        )
    );
    assert_eq!(
        match kind {
            Kind::Claude => crate::auth::claude::default_account_label(),
            Kind::OpenAi => crate::auth::codex::default_account_label(),
        }
        .unwrap()
        .as_deref(),
        Some(initial.label.as_str())
    );
    assert_eq!(
        match kind {
            Kind::Claude => crate::auth::claude::get_active_account_override(),
            Kind::OpenAi => crate::auth::codex::get_active_account_override(),
        },
        before_override
    );
}

#[tokio::test]
async fn queued_pool_route_accepts_the_same_record_after_rename() {
    let _home = EnvGuard::save(&["JCODE_GLOBAL_HOME"]);
    for kind in Kind::ALL {
        queued_pool_route(kind, "eligible", true, true).await;
    }
}

#[tokio::test]
async fn queued_pool_route_rejects_excluded_record_despite_eligible_old_label() {
    let _home = EnvGuard::save(&["JCODE_GLOBAL_HOME"]);
    for kind in Kind::ALL {
        queued_pool_route(kind, "excluded", true, false).await;
    }
}

#[tokio::test]
async fn queued_pool_route_keeps_uuid_and_manual_consent_guards() {
    let _home = EnvGuard::save(&["JCODE_GLOBAL_HOME"]);
    for kind in Kind::ALL {
        for (change, automatic, accepted) in [
            ("removed", true, false),
            ("excluded", false, true),
            ("disabled", true, false),
            ("source-excluded", true, false),
        ] {
            queued_pool_route(kind, change, automatic, accepted).await;
        }
    }
}
#[test]
fn automatic_failover_consent_uses_window_source_and_validates_retained_identity() {
    let _home = EnvGuard::save(&["JCODE_GLOBAL_HOME"]);
    for kind in Kind::ALL {
        let _restore = OverrideGuard(
            kind,
            match kind {
                Kind::Claude => crate::auth::claude::get_active_account_override(),
                Kind::OpenAi => crate::auth::codex::get_active_account_override(),
            },
        );
        let legacy = saved(kind, &format!("legacy-{}", kind.key()));
        let actual = saved(kind, &format!("actual-{}", kind.key()));
        match kind {
            Kind::Claude => crate::auth::claude::set_active_account(&legacy.label),
            Kind::OpenAi => crate::auth::codex::set_active_account(&legacy.label),
        }
        .unwrap();
        let a = crate::auth::account_pool::account_key(kind.key(), Some(&legacy.label));
        let b = crate::auth::account_pool::account_key(kind.key(), Some(&actual.label));
        let agent_for = |pin: Option<AccountPin>, serving: Option<String>| {
            Agent::new(
                Arc::new(CapturedProvider {
                    kind,
                    pin: StdMutex::new(pin),
                    serving,
                }),
                Registry::empty(),
            )
        };
        crate::auth::account_pool::AccountPool {
            members: vec![a.clone()],
            excluded: vec![b.clone()],
            ..Default::default()
        }
        .save()
        .unwrap();
        assert!(
            !automatic_failover_source_is_pool_member(&agent_for(None, Some(actual.label.clone()))),
            "an excluded window source must not borrow the legacy selector's consent"
        );
        assert!(
            !automatic_failover_source_is_pool_member(&agent_for(None, None)),
            "an unknown external source must not borrow another account's consent"
        );
        crate::auth::account_pool::AccountPool {
            members: vec![b.clone()],
            excluded: vec![a.clone()],
            ..Default::default()
        }
        .save()
        .unwrap();
        assert!(automatic_failover_source_is_pool_member(&agent_for(
            None,
            Some(actual.label.clone())
        )));
        let pinned = agent_for(Some(actual.clone()), None);
        assert!(automatic_failover_source_is_pool_member(&pinned));
        let renamed = format!("consent-renamed-{}", kind.key());
        match kind {
            Kind::Claude => crate::auth::claude::rename_account(&actual.label, &renamed),
            Kind::OpenAi => crate::auth::codex::rename_account(&actual.label, &renamed),
        }
        .unwrap();
        assert!(
            automatic_failover_source_is_pool_member(&pinned),
            "the same retained identity must follow its renamed pool membership"
        );
        match kind {
            Kind::Claude => crate::auth::claude::remove_account(&renamed),
            Kind::OpenAi => crate::auth::codex::remove_account(&renamed),
        }
        .unwrap();
        let replacement = saved(kind, &actual.label);
        assert_ne!(replacement.record_id, actual.record_id);
        crate::auth::account_pool::AccountPool {
            members: vec![b],
            excluded: vec![a],
            ..Default::default()
        }
        .save()
        .unwrap();
        assert!(
            !automatic_failover_source_is_pool_member(&pinned),
            "a reused label must not authorize the removed runtime identity"
        );
    }
}
