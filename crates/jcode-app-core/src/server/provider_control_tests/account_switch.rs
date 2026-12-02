struct PinnedAccountSwitchProvider {
    route: StdRwLock<crate::provider::RouteSelection>,
}

#[async_trait]
impl Provider for PinnedAccountSwitchProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        panic!("account switch must not send a model request")
    }

    fn name(&self) -> &str {
        "OpenAI"
    }
    fn model(&self) -> String {
        self.route.read().unwrap().model.clone()
    }
    fn set_route_selection(
        &self,
        selection: &crate::provider::RouteSelection,
    ) -> anyhow::Result<()> {
        if selection.account_label() == Some("missing") {
            anyhow::bail!("No saved account named missing");
        }
        *self.route.write().unwrap() = selection.clone();
        Ok(())
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.route
            .read()
            .unwrap()
            .account_label()
            .map(str::to_owned)
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(jcode_provider_core::ResolvedCredential::Oauth)
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            route: StdRwLock::new(self.route.read().unwrap().clone()),
        })
    }
}

#[tokio::test]
async fn account_switch_rebinds_pinned_session_and_acknowledges_same_model_identity() {
    let _guard = EnvGuard::save(&[]);
    let provider: Arc<dyn Provider> = Arc::new(PinnedAccountSwitchProvider {
        route: StdRwLock::new(crate::provider::RouteSelection {
            model: "arbitrary-future-model".into(),
            runtime_key: jcode_provider_core::RuntimeKey::OpenAIOAuth,
            api_method: "openai-oauth@first".into(),
            provider_label: "OpenAI".into(),
            detail: String::new(),
        }),
    });
    let mut session_agent = Agent::new(provider, Registry::empty());
    session_agent.persist_session_now().unwrap();
    let agent = Arc::new(Mutex::new(session_agent));
    let (tx, mut rx) = mpsc::unbounded_channel();
    for label in ["second", "third", "first"] {
        spawn_account_switch_refresh(
            81,
            "openai",
            jcode_provider_core::AccountPin::new(label, None),
            Arc::clone(&agent),
            tx.clone(),
        )
        .await;
        let mut acknowledged = false;
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(event) = rx.recv().await {
                match event {
                    ServerEvent::ModelChanged {
                        id: 81,
                        model,
                        provider_oauth_account_label,
                        error,
                        ..
                    } => {
                        assert_eq!(model, "arbitrary-future-model");
                        assert_eq!(provider_oauth_account_label.as_deref(), Some(label));
                        assert!(error.is_none());
                        acknowledged = true;
                    }
                    ServerEvent::Done { id: 81 } => break,
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert!(
            acknowledged,
            "a same-model account switch needs an identity acknowledgement"
        );
        let agent = agent.lock().await;
        assert_eq!(
            agent.provider_handle().oauth_account_label().as_deref(),
            Some(label)
        );
        assert_eq!(
            agent.session_route_api_method().as_deref(),
            Some(format!("openai-oauth@{label}").as_str())
        );
        let saved = crate::session::Session::load(agent.session_id()).unwrap();
        assert_eq!(saved.route_api_method, agent.session_route_api_method());
    }
    let mut agent = agent.lock().await;
    apply_account_switch(
        82,
        "openai",
        &jcode_provider_core::AccountPin::new("missing", None),
        &mut agent,
        &tx,
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(ServerEvent::ModelChanged {
            id: 82,
            error: Some(_),
            ..
        })
    ));
    assert_eq!(
        agent.provider_handle().oauth_account_label().as_deref(),
        Some("first")
    );
    assert_eq!(
        agent.session_route_api_method().as_deref(),
        Some("openai-oauth@first")
    );
}
