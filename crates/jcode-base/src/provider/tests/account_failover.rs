#[derive(Clone)]
struct AccountRoutingStreamProvider {
    attempts: Arc<Mutex<Vec<String>>>,
    failures: HashMap<String, String>,
}

#[async_trait::async_trait]
impl Provider for AccountRoutingStreamProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        use crate::message::{ConnectionPhase, StreamEvent};
        let label = auth::codex::active_account_label().expect("active test login");
        self.attempts.lock().unwrap().push(label.clone());
        let mut events = vec![
            Ok(StreamEvent::ConnectionType {
                connection: "https/sse".into(),
            }),
            Ok(StreamEvent::ConnectionPhase {
                phase: ConnectionPhase::SendingRequest,
            }),
        ];
        match self.failures.get(&label) {
            Some(error) if error.starts_with("event:") => events.push(Ok(StreamEvent::Error {
                message: error.trim_start_matches("event:").into(),
                retry_after_secs: Some(60),
            })),
            Some(error) => events.push(Err(anyhow!("{error}"))),
            None => {
                events.push(Ok(StreamEvent::ConnectionPhase {
                    phase: ConnectionPhase::WaitingForResponse,
                }));
                events.push(Ok(StreamEvent::TextDelta(format!("served by {label}"))));
                events.push(Ok(StreamEvent::MessageEnd { stop_reason: None }));
            }
        }
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "OpenAI"
    }
    fn model(&self) -> String {
        "gpt-5.4".into()
    }
    fn credential_mode(&self) -> CredentialMode {
        CredentialMode::OAuth
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

struct AccountRoutingFixtureCleanup;

#[test]
fn account_router_skips_known_exhausted_alternates_without_runtime_errors() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let (provider, _, _cleanup) = account_routing_fixture(&[]);
        let _quota = exhausted_login("openai-fox");
        assert_eq!(
            MultiProvider::same_provider_account_candidates(ActiveProvider::OpenAI),
            vec!["openai-panda".to_string()]
        );
        drop(provider);
    });
}

#[test]
fn bound_account_router_checks_known_quota_before_sending_in_both_modes() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            for split in [false, true] {
                let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
                bind_fixture_account(&provider, &attempts, "openai-otter", &[]);
                let _quota = exhausted_login("openai-otter");
                let result = if split {
                    provider
                        .complete_split(&[], &[], "static", "dynamic", None)
                        .await
                } else {
                    provider.complete(&[], &[], "system", None).await
                };
                let error = result
                    .err()
                    .expect("exhausted login must route before sending");
                assert!(parse_failover_prompt_message(&error.to_string()).is_some());
                assert!(attempts.lock().unwrap().is_empty());
            }
        });
    });
}

impl Drop for AccountRoutingFixtureCleanup {
    fn drop(&mut self) {
        clear_provider_unavailable_for_account("openai-api");
        clear_provider_unavailable_for_account("anthropic-api");
        for label in ["openai-otter", "openai-fox", "openai-panda", "openai-wolf"] {
            super::models::clear_openai_provider_unavailability_for_account_label(Some(label));
        }
    }
}

fn account_routing_fixture(
    failures: &[(&str, &str)],
) -> (
    MultiProvider,
    Arc<Mutex<Vec<String>>>,
    AccountRoutingFixtureCleanup,
) {
    let provider = test_multi_provider_with_openai();
    let labels = ["openai-otter", "openai-fox", "openai-panda", "openai-wolf"];
    // Import named logins explicitly. New-login allocation generates numbered IDs.
    let template = auth::codex::list_accounts().unwrap().remove(0);
    auth::codex::save_auth_file(&auth::codex::JcodeOpenAiAuthFile {
        active_openai_account: Some(labels[0].into()),
        openai_accounts: labels.iter().map(|label| auth::codex::OpenAiAccount {
            label: (*label).into(),
            ..template.clone()
        }).collect(),
    }).unwrap();
    for label in labels {
        auth::codex::set_active_account_override(Some(label.into()));
        clear_provider_unavailable_for_account("openai");
    }
    let labels = ["openai-otter", "openai-fox", "openai-panda"];
    crate::auth::account_pool::AccountPool {
        members: labels
            .iter()
            .map(|label| format!("openai:{label}"))
            .collect(),
        excluded: auth::codex::list_accounts()
            .unwrap()
            .into_iter()
            .filter(|account| !labels.contains(&account.label.as_str()))
            .map(|account| format!("openai:{}", account.label))
            .collect(),
        ..Default::default()
    }
    .save()
    .expect("save fixture pool");
    auth::codex::set_active_account_override(Some("openai-otter".into()));
    let attempts = Arc::new(Mutex::new(Vec::new()));
    *provider.openai.write().unwrap() = Some(Arc::new(AccountRoutingStreamProvider {
        attempts: Arc::clone(&attempts),
        failures: failures
            .iter()
            .map(|(label, error)| ((*label).into(), (*error).into()))
            .collect(),
    }));
    (provider, attempts, AccountRoutingFixtureCleanup)
}

#[test]
fn denied_model_offers_an_enrolled_alternate_without_cooling_the_login() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            let (provider, attempts, _cleanup) = account_routing_fixture(&[(
                "openai-otter",
                "OpenAI API error 403 Forbidden: Your account does not have access to this model",
            )]);
            let error = provider
                .complete(&[], &[], "system", None)
                .await
                .err()
                .unwrap();
            let prompt = parse_failover_prompt_message(&error.to_string()).unwrap();
            assert_eq!(
                prompt.target_route.as_deref(),
                Some("openai-oauth@openai-fox:gpt-5.4")
            );
            assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
            assert!(
                super::models::provider_unavailability_detail_for_account_label(
                    "openai",
                    Some("openai-otter")
                )
                .is_none()
            );
        });
    });
}

#[test]
fn account_router_prompts_before_any_alternate_request_in_both_completion_modes() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            for split in [false, true] {
                let (provider, attempts, _cleanup) =
                    account_routing_fixture(&[("openai-otter", "429 Too Many Requests")]);
                let runtime = provider.openai_provider().unwrap();
                let result = if split {
                    provider
                        .complete_split(&[], &[], "static", "dynamic", None)
                        .await
                } else {
                    provider.complete(&[], &[], "system", None).await
                };
                let error = result.err().expect("return pre-switch prompt");
                let prompt = parse_failover_prompt_message(&error.to_string()).unwrap();
                assert_eq!(
                    prompt.target_route.as_deref(),
                    Some("openai-oauth@openai-fox:gpt-5.4")
                );
                assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
                assert_eq!(
                    auth::codex::active_account_label().as_deref(),
                    Some("openai-otter")
                );
                assert!(Arc::ptr_eq(&runtime, &provider.openai_provider().unwrap()));
                assert!(
                    super::models::provider_unavailability_detail_for_account_label(
                        "openai",
                        Some("openai-otter")
                    )
                    .is_some()
                );
                assert!(
                    super::models::provider_unavailability_detail_for_account_label(
                        "openai",
                        Some("openai-fox")
                    )
                    .is_none()
                );
            }
        });
    });
}

#[test]
fn account_router_cached_failure_skips_spent_and_excluded_accounts_without_requests() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
            super::models::record_provider_unavailable_for_account_label(
                "openai",
                Some("openai-otter"),
                "quota exhausted",
            );
            super::models::record_provider_unavailable_for_account_label(
                "openai",
                Some("openai-fox"),
                "quota exhausted",
            );
            let error = provider
                .complete(&[], &[], "system", None)
                .await
                .err()
                .unwrap();
            let prompt = parse_failover_prompt_message(&error.to_string()).unwrap();
            assert_eq!(
                prompt.target_route.as_deref(),
                Some("openai-oauth@openai-panda:gpt-5.4")
            );
            assert!(attempts.lock().unwrap().is_empty());
            assert!(!MultiProvider::is_failover_route_pool_approved(
                "openai-oauth@openai-wolf:gpt-5.4"
            ));
            assert!(!MultiProvider::is_failover_route_pool_approved(
                "openai-oauth@openai-fox:gpt-5.4"
            ));
        });
    });
}

#[test]
fn account_router_does_not_rotate_invalid_requests() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            let (provider, attempts, _cleanup) =
                account_routing_fixture(&[("openai-otter", "400 invalid encrypted_content")]);
            let error = provider
                .complete(&[], &[], "system", None)
                .await
                .err()
                .unwrap();
            assert_eq!(error.to_string(), "400 invalid encrypted_content");
            assert!(parse_failover_prompt_message(&error.to_string()).is_none());
            assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
            assert!(provider_unavailability_detail_for_account("openai").is_none());
        });
    });
}

#[test]
fn account_router_respects_disabled_failover() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            crate::env::set_var("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER", "false");
            let (provider, attempts, _cleanup) =
                account_routing_fixture(&[("openai-otter", "429 Too Many Requests")]);
            assert!(!has_eligible_alternate_account("openai"));
            let error = provider
                .complete(&[], &[], "system", None)
                .await
                .err()
                .expect("surface account error when no cross-provider pool route exists");
            assert!(parse_failover_prompt_message(&error.to_string()).is_none());
            assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
        });
    });
}

#[derive(Clone)]
struct ApiKeyAccountRoutingProvider {
    inner: AccountRoutingStreamProvider,
    mode: CredentialMode,
    synchronous_limit: bool,
}

#[async_trait::async_trait]
impl Provider for ApiKeyAccountRoutingProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let stream = self
            .inner
            .complete(messages, tools, system, resume_session_id)
            .await?;
        if self.synchronous_limit {
            return Err(anyhow!("429 Too Many Requests"));
        }
        Ok(stream)
    }

    fn credential_mode(&self) -> CredentialMode {
        self.mode
    }

    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(jcode_provider_core::ResolvedCredential::ApiKey)
    }

    fn name(&self) -> &str {
        "OpenAI"
    }

    fn model(&self) -> String {
        "gpt-5.4".into()
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[test]
fn account_router_api_key_requests_ignore_and_preserve_oauth_cooldown() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            use futures::StreamExt;
            for mode in [CredentialMode::ApiKey] {
                for split in [false, true] {
                    let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
                    record_provider_unavailable_for_account(
                        "openai",
                        "saved OAuth quota exhausted",
                    );
                    *provider.openai.write().unwrap() =
                        Some(Arc::new(ApiKeyAccountRoutingProvider {
                            inner: AccountRoutingStreamProvider {
                                attempts: attempts.clone(),
                                failures: HashMap::new(),
                            },
                            mode,
                            synchronous_limit: false,
                        }));
                    let mut stream = if split {
                        provider
                            .complete_split(&[], &[], "static", "dynamic", None)
                            .await
                    } else {
                        provider.complete(&[], &[], "system", None).await
                    }
                    .expect("OAuth cooldown must not block an API-key request");
                    let mut text = String::new();
                    while let Some(event) = stream.next().await {
                        if let crate::message::StreamEvent::TextDelta(delta) = event.unwrap() {
                            text.push_str(&delta);
                        }
                    }
                    assert_eq!(text, "served by openai-otter");
                    assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
                    assert_eq!(
                        auth::codex::active_account_label().as_deref(),
                        Some("openai-otter")
                    );
                    assert!(
                        provider_unavailability_detail_for_account("openai")
                            .unwrap()
                            .contains("saved OAuth quota exhausted")
                    );
                }
            }
        });
    });
}

#[test]
fn account_router_api_key_limit_does_not_rotate_or_poison_oauth_accounts() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            for mode in [CredentialMode::ApiKey] {
                let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
                *provider.openai.write().unwrap() = Some(Arc::new(ApiKeyAccountRoutingProvider {
                    inner: AccountRoutingStreamProvider {
                        attempts: attempts.clone(),
                        failures: HashMap::new(),
                    },
                    mode,
                    synchronous_limit: true,
                }));
                let error = provider
                    .complete(&[], &[], "system", None)
                    .await
                    .err()
                    .expect("API key is limited");
                assert!(
                    parse_failover_prompt_message(&error.to_string()).is_none(),
                    "excluded API source must not initiate automatic pool routing"
                );
                assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
                assert_eq!(
                    auth::codex::active_account_label().as_deref(),
                    Some("openai-otter")
                );
                for label in ["openai-otter", "openai-fox", "openai-panda"] {
                    assert!(
                        super::models::provider_unavailability_detail_for_account_label(
                            "openai",
                            Some(label)
                        )
                        .is_none()
                    );
                }
            }
        });
    });
}

struct BoundAccountRoutingProvider {
    model: &'static str,
    attempts: Arc<Mutex<Vec<String>>>,
    failures: HashMap<String, String>,
    label: Mutex<String>,
    mode: Mutex<CredentialMode>,
}

#[async_trait::async_trait]
impl Provider for BoundAccountRoutingProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume: Option<&str>,
    ) -> Result<EventStream> {
        assert_eq!(
            *self.mode.lock().unwrap(),
            CredentialMode::OAuth,
            "Auto would spend API credits after OAuth failure"
        );
        let label = self
            .oauth_account_label()
            .or_else(|| self.implicit_oauth_account_label())
            .unwrap();
        self.attempts.lock().unwrap().push(label.clone());
        let event = match self.failures.get(&label) {
            Some(error) => Err(anyhow!("{error}")),
            None => Ok(crate::message::StreamEvent::TextDelta(format!(
                "served by {label}"
            ))),
        };
        Ok(Box::pin(futures::stream::iter(vec![event])))
    }
    fn name(&self) -> &str {
        "OpenAI"
    }
    fn model(&self) -> String {
        self.model.into()
    }
    fn credential_mode(&self) -> CredentialMode {
        *self.mode.lock().unwrap()
    }
    fn oauth_account_label(&self) -> Option<String> {
        let label = self.label.lock().unwrap();
        (!label.is_empty()).then(|| label.clone())
    }
    fn implicit_oauth_account_label(&self) -> Option<String> {
        if self.model.starts_with("claude") {
            auth::claude::active_account_label()
        } else {
            auth::codex::active_account_label()
        }
    }
    fn context_window(&self) -> usize {
        1024
    }
    fn set_oauth_account(&self, label: Option<&str>) -> Result<()> {
        *self.label.lock().unwrap() = label.unwrap_or_default().to_owned();
        Ok(())
    }
    fn set_credential_mode(&self, mode: CredentialMode) -> Result<()> {
        *self.mode.lock().unwrap() = mode;
        Ok(())
    }
    fn set_model(&self, _model: &str) -> Result<()> {
        Ok(())
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            model: self.model,
            attempts: self.attempts.clone(),
            failures: self.failures.clone(),
            label: Mutex::new(self.label.lock().unwrap().clone()),
            mode: Mutex::new(*self.mode.lock().unwrap()),
        })
    }
}

fn bind_fixture_account(
    provider: &MultiProvider,
    attempts: &Arc<Mutex<Vec<String>>>,
    label: &str,
    failures: &[(&str, &str)],
) {
    *provider.openai.write().unwrap() = Some(Arc::new(BoundAccountRoutingProvider {
        model: "gpt-5.4",
        attempts: attempts.clone(),
        failures: failures
            .iter()
            .map(|(label, error)| ((*label).into(), (*error).into()))
            .collect(),
        label: Mutex::new(label.into()),
        mode: Mutex::new(CredentialMode::OAuth),
    }));
}

#[test]
fn pinned_complete_can_cross_pool_boundary_for_context_or_disabled_same_provider() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            crate::env::set_var("ANTHROPIC_API_KEY", "sk-test-cross-pool");
            for (same_provider_enabled, failure) in [
                (true, "context length exceeded"),
                (false, "429 quota exhausted"),
            ] {
                crate::env::set_var(
                    "JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER",
                    if same_provider_enabled {
                        "true"
                    } else {
                        "false"
                    },
                );
                for split in [false, true] {
                    let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
                    bind_fixture_account(
                        &provider,
                        &attempts,
                        "openai-otter",
                        &[("openai-otter", failure)],
                    );
                    let mut pool = crate::auth::account_pool::AccountPool::load();
                    pool.members.insert(1, "anthropic-api".into());
                    pool.save().unwrap();
                    let result = if split {
                        provider
                            .complete_split(&[], &[], "static", "dynamic", None)
                            .await
                    } else {
                        provider.complete(&[], &[], "system", None).await
                    };
                    let error = result.err().expect("pre-switch cross-provider prompt");
                    let prompt = parse_failover_prompt_message(&error.to_string())
                        .expect("typed exact route prompt");
                    assert_eq!(prompt.to_provider, "claude");
                    let route = prompt.target_route.expect("exact API route");
                    assert!(route.starts_with("claude-api:"), "{route}");
                    assert!(MultiProvider::is_failover_route_pool_approved(&route));
                    assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
                    assert_eq!(
                        provider.oauth_account_label().as_deref(),
                        Some("openai-otter")
                    );
                    assert_eq!(
                        auth::codex::active_account_label().as_deref(),
                        Some("openai-otter")
                    );
                    assert_eq!(
                        super::models::provider_unavailability_detail_for_account_label(
                            "openai",
                            Some("openai-otter")
                        )
                        .is_some(),
                        !same_provider_enabled,
                        "context-only failure must not poison account cooldown"
                    );
                    if same_provider_enabled {
                        let model = route.split_once(':').unwrap().1;
                        assert!(
                            super::models::context_limit_for_model_with_provider(
                                model,
                                Some("claude")
                            )
                            .unwrap()
                                > 1024
                        );
                    }
                }
            }
        });
    });
}

#[test]
fn auto_subscription_failure_is_pinned_before_any_api_spending() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
            let mut pool = crate::auth::account_pool::AccountPool::load();
            pool.excluded.push("openai-api".into());
            pool.save().unwrap();
            let original = Arc::new(BoundAccountRoutingProvider {
                model: "gpt-5.4",
                attempts: attempts.clone(),
                failures: [("openai-otter".into(), "401 OAuth refresh rejected".into())].into(),
                label: Mutex::new("unbound".into()),
                mode: Mutex::new(CredentialMode::Auto),
            });
            *provider.openai.write().unwrap() = Some(original.clone());
            let global_before = auth::codex::active_account_label();
            let error = provider
                .complete(&[], &[], "system", None)
                .await
                .err()
                .unwrap();
            let prompt = parse_failover_prompt_message(&error.to_string()).unwrap();
            assert_eq!(
                prompt.target_route.as_deref(),
                Some("openai-oauth@openai-fox:gpt-5.4")
            );
            assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
            assert_eq!(
                provider.oauth_account_label().as_deref(),
                Some("openai-otter")
            );
            assert_eq!(
                provider.openai_provider().unwrap().credential_mode(),
                CredentialMode::OAuth
            );
            assert_eq!(original.credential_mode(), CredentialMode::Auto);
            assert_eq!(original.oauth_account_label().as_deref(), Some("unbound"));
            assert_eq!(auth::codex::active_account_label(), global_before);
        });
    });
}

include!("first_hop.rs");

#[test]
fn auto_initial_account_skips_known_quota_before_sending_in_both_modes() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            for split in [false, true] {
                let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
                bind_fixture_account(&provider, &attempts, "unbound", &[]);
                provider.openai_provider().unwrap().set_credential_mode(CredentialMode::Auto).unwrap();
                let _quota = [exhausted_login("openai-otter"), exhausted_login("openai-fox")];
                assert!(models::provider_unavailability_detail_for_account_label(
                    "openai", Some("openai-otter")
                ).is_none(), "quota is known without a prior request failure");
                let original = provider.openai_provider().unwrap();
                let result = if split {
                    provider.complete_split(&[], &[], "static", "dynamic", None).await
                } else {
                    provider.complete(&[], &[], "system", None).await
                };
                assert!(result.is_ok(), "initial Auto must choose the ready pool member, not prompt after binding the exhausted one");
                assert_eq!(*attempts.lock().unwrap(), ["openai-panda"]);
                assert_eq!(provider.oauth_account_label().as_deref(), Some("openai-panda"));
                assert_eq!(provider.credential_mode(), CredentialMode::OAuth);
                assert_eq!(original.credential_mode(), CredentialMode::Auto);
                assert_eq!(auth::codex::active_account_label().as_deref(), Some("openai-otter"));
            }
        });
    });
}

#[test]
fn auto_initial_anthropic_account_skips_weekly_quota_without_cooldown() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
        for label in ["claude-1", "claude-2", "claude-3"] {
            auth::claude::upsert_account(auth::claude::AnthropicAccount {
                label: label.into(),
                access: "access".into(),
                refresh: "refresh".into(),
                expires: chrono::Utc::now().timestamp_millis() + 86_400_000,
                email: None,
                subscription_type: Some("max".into()),
                scopes: vec![],
            })
            .unwrap();
            models::clear_claude_provider_unavailability_for_account_label(Some(label));
        }
        auth::claude::set_active_account_override(Some("claude-1".into()));
        let pool = crate::auth::account_pool::AccountPool {
            members: vec!["claude:claude-1".into(), "claude:claude-2".into()],
            excluded: vec!["claude:claude-3".into()],
            ..Default::default()
        };
        pool.save().unwrap();
        let original = Arc::new(BoundAccountRoutingProvider {
            model: "claude-sonnet-4-6",
            attempts,
            failures: HashMap::new(),
            label: Mutex::new("unbound".into()),
            mode: Mutex::new(CredentialMode::Auto),
        });
        *provider.anthropic.write().unwrap() = Some(original.clone());
        let _quota = LoginQuota("claude-1");
        let reset = (chrono::Utc::now().timestamp() + 7200).to_string();
        let mut headers = reqwest::header::HeaderMap::new();
        for (name, value) in [
            ("anthropic-ratelimit-unified-5h-utilization", "0.1"),
            ("anthropic-ratelimit-unified-7d-utilization", "1"),
            ("anthropic-ratelimit-unified-5h-reset", reset.as_str()),
            ("anthropic-ratelimit-unified-7d-reset", reset.as_str()),
        ] {
            headers.insert(name, value.parse().unwrap());
        }
        crate::usage::record_anthropic_response_limits("access", Some("claude-1"), &headers);
        provider
            .bind_auto_account_for_request(ActiveProvider::Claude)
            .unwrap();
        assert_eq!(
            provider
                .selected_account_for_provider(ActiveProvider::Claude)
                .as_deref(),
            Some("claude-2")
        );
        assert_eq!(
            auth::claude::active_account_label().as_deref(),
            Some("claude-1")
        );
        assert_eq!(original.credential_mode(), CredentialMode::Auto);
        original.set_credential_mode(CredentialMode::OAuth).unwrap();
        original.set_oauth_account(None).unwrap();
        *provider.anthropic.write().unwrap() = Some(original.clone());
        provider
            .bind_auto_account_for_request(ActiveProvider::Claude)
            .unwrap();
        assert_eq!(
            provider
                .selected_account_for_provider(ActiveProvider::Claude)
                .as_deref(),
            Some("claude-2")
        );
        assert_eq!(original.oauth_account_label(), None);
        assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
    });
}

#[test]
fn auto_initial_quota_routing_preserves_pins_disabled_failover_and_pool_boundaries() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        for case in [
            "pinned",
            "api",
            "disabled",
            "no-ready",
            "excluded-targets",
            "excluded-source",
        ] {
            crate::env::set_var(
                "JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER",
                if case == "disabled" { "false" } else { "true" },
            );
            let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
            bind_fixture_account(&provider, &attempts, "openai-otter", &[]);
            let original = provider.openai_provider().unwrap();
            original
                .set_credential_mode(match case {
                    "pinned" => CredentialMode::OAuth,
                    "api" => CredentialMode::ApiKey,
                    _ => CredentialMode::Auto,
                })
                .unwrap();
            let mut _quota = vec![exhausted_login("openai-otter")];
            if case == "no-ready" {
                _quota.extend([exhausted_login("openai-fox"), exhausted_login("openai-panda")]);
            }
            let mut pool = crate::auth::account_pool::AccountPool::load();
            pool.excluded.push("openai-api".into());
            if case == "excluded-source" {
                pool.excluded.push("openai:openai-otter".into());
            }
            if case == "excluded-targets" {
                pool.members.retain(|member| {
                    !matches!(member.as_str(), "openai:openai-fox" | "openai:openai-panda")
                });
                pool.excluded
                    .extend(["openai:openai-fox".into(), "openai:openai-panda".into()]);
            }
            pool.save().unwrap();
            provider
                .bind_auto_account_for_request(ActiveProvider::OpenAI)
                .unwrap();
            assert_eq!(
                provider
                    .openai_provider()
                    .unwrap()
                    .oauth_account_label()
                    .as_deref(),
                Some("openai-otter"),
                "{case}"
            );
            assert_eq!(
                provider.openai_provider().unwrap().credential_mode(),
                match case {
                    "api" => CredentialMode::ApiKey,
                    _ => CredentialMode::OAuth,
                },
                "{case}"
            );
            assert!(attempts.lock().unwrap().is_empty());
            assert_eq!(
                auth::codex::active_account_label().as_deref(),
                Some("openai-otter")
            );
            assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
        }
    });
}

#[test]
fn exact_target_readiness_rejects_dead_refresh_and_unavailable_model() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let (_provider, _attempts, _cleanup) = account_routing_fixture(&[]);
        let route = "openai-oauth@openai-fox:gpt-5.4";
        auth::codex::upsert_account_from_tokens("openai-fox", "expired", "", None, Some(1))
            .unwrap();
        assert!(!MultiProvider::is_failover_route_pool_approved(route));
        auth::codex::upsert_account_from_tokens(
            "openai-fox",
            "expired",
            "dead-refresh-fox",
            None,
            Some(1),
        )
        .unwrap();
        crate::auth::refresh_state::record_permanent_rejection(
            "openai",
            "dead-refresh-fox",
            "invalid_grant",
        )
        .unwrap();
        assert!(!MultiProvider::is_failover_route_pool_approved(route));
        auth::codex::upsert_account_from_tokens(
            "openai-fox",
            "fresh",
            "new-refresh-fox",
            None,
            None,
        )
        .unwrap();
        assert!(MultiProvider::is_failover_route_pool_approved(route));
        super::models::record_model_unavailable_for_scope(
            "openai-fox",
            "gpt-5.4",
            "model access denied",
        );
        assert!(!MultiProvider::is_failover_route_pool_approved(route));
        super::models::clear_model_unavailable_for_scope("openai-fox", "gpt-5.4");
        assert!(!MultiProvider::is_failover_route_pool_approved(
            "openai-oauth@openai-fox:not-a-model"
        ));
    });
}

#[test]
fn context_failover_never_offers_known_too_small_routes() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let (provider, _attempts, _cleanup) = account_routing_fixture(&[]);
        assert!(
            provider
                .cross_provider_pool_prompt(
                    ActiveProvider::OpenAI,
                    ActiveProvider::Claude,
                    "context length exceeded".into(),
                    0,
                    usize::MAX
                )
                .is_none()
        );
    });
}

#[test]
fn pinned_account_prompts_use_session_identity_and_apply_without_global_override() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            use futures::StreamExt;
            // A recovered earlier pool member is eligible too. Give the intended
            // alternative actual headroom rather than assuming cyclic slot order.
            let _quota = reported_usage("openai-panda", 0.2, 0.3);
            for split in [false, true] {
                let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
                // The fixture leaves the global override on openai-otter, which
                // is the initial failover source; pinning the global to a
                // different account keeps this test catching a set_model()
                // that wrongly rewrites the global. (4837664692)
                auth::codex::set_active_account_override(Some("openai-wolf".into()));
                bind_fixture_account(
                    &provider,
                    &attempts,
                    "openai-fox",
                    &[("openai-fox", "429 quota exhausted")],
                );
                let sibling = provider.fork();
                let result = if split {
                    provider
                        .complete_split(&[], &[], "static", "dynamic", None)
                        .await
                } else {
                    provider.complete(&[], &[], "system", None).await
                };
                let error = result.err().unwrap();
                let prompt = parse_failover_prompt_message(&error.to_string()).unwrap();
                let route = prompt.target_route.unwrap();
                assert_eq!(route, "openai-oauth@openai-panda:gpt-5.4");
                assert_eq!(*attempts.lock().unwrap(), ["openai-fox"]);
                assert_eq!(
                    provider.oauth_account_label().as_deref(),
                    Some("openai-fox")
                );
                assert_eq!(sibling.oauth_account_label().as_deref(), Some("openai-fox"));
                assert!(
                    super::models::provider_unavailability_detail_for_account_label(
                        "openai",
                        Some("openai-fox")
                    )
                    .is_some()
                );
                assert!(
                    super::models::provider_unavailability_detail_for_account_label(
                        "openai",
                        Some("openai-otter")
                    )
                    .is_none()
                );
                assert!(MultiProvider::is_failover_route_pool_approved(&route));
                provider.set_model(&route).unwrap();
                let mut stream = provider.complete(&[], &[], "system", None).await.unwrap();
                assert!(stream.next().await.unwrap().is_ok());
                assert_eq!(*attempts.lock().unwrap(), ["openai-fox", "openai-panda"]);
                assert_eq!(
                    provider.oauth_account_label().as_deref(),
                    Some("openai-panda")
                );
                assert_eq!(sibling.oauth_account_label().as_deref(), Some("openai-fox"));
                assert_eq!(
                    auth::codex::active_account_label().as_deref(),
                    Some("openai-wolf")
                );
            }
        });
    });
}

#[test]
fn available_earlier_account_precedes_metered_route_after_work_exhaustion() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            let provider = test_multi_provider_with_openai();
            let personal = auth::codex::upsert_account_from_tokens("personal", "a", "ra", None, None).unwrap();
            let work = auth::codex::upsert_account_from_tokens("work", "b", "rb", None, None).unwrap();
            bind_fixture_account(&provider, &Arc::new(Mutex::new(Vec::new())), &work, &[]);
            models::persist_openai_model_catalog_for_scope(&personal, &models::OpenAIModelCatalog {
                available_models: vec!["gpt-5.4".into()],
                context_limits: HashMap::from([("gpt-5.4".into(), 100_000)]),
                ..Default::default()
            });
            let mut pool = crate::auth::account_pool::AccountPool::default();
            pool.members = vec![format!("openai:{personal}"), format!("openai:{work}"), "openai-api".into()];
            for key in pool.members.clone() {
                pool.set_priority(&key, 0);
            }
            pool.save().unwrap();
            let prompt = provider.cross_provider_pool_prompt(
                ActiveProvider::OpenAI,
                ActiveProvider::OpenAI,
                "OAuth usage exhausted".into(),
                0,
                0,
            ).expect("available pooled credential");
            assert_eq!(
                prompt.target_route,
                Some(format!("openai-oauth@{personal}:gpt-5.4"))
            );
        });
    });
}

#[test]
fn pool_order_can_choose_explicit_api_before_same_vendor_oauth() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
            bind_fixture_account(
                &provider,
                &attempts,
                "openai-otter",
                &[("openai-otter", "429 quota exhausted")],
            );
            let mut pool = crate::auth::account_pool::AccountPool::load();
            pool.members.insert(1, "openai-api".into());
            // Explicit priority may opt a metered identity ahead of subscriptions.
            pool.set_priority("openai-api", 0);
            pool.save().unwrap();
            let error = provider
                .complete(&[], &[], "system", None)
                .await
                .err()
                .unwrap();
            let prompt = parse_failover_prompt_message(&error.to_string()).unwrap();
            let route = prompt.target_route.unwrap();
            assert!(
                route.starts_with("openai-api:"),
                "exact metered identity should follow configured order: {route}"
            );
            assert!(MultiProvider::is_failover_route_pool_approved(&route));
            assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
            pool.members.retain(|key| key != "openai-api");
            pool.excluded.push("openai-api".into());
            pool.save().unwrap();
            assert!(!MultiProvider::is_failover_route_pool_approved(&route));
            let error = provider
                .complete(&[], &[], "system", None)
                .await
                .err()
                .unwrap();
            let prompt = parse_failover_prompt_message(&error.to_string()).unwrap();
            assert_eq!(
                prompt.target_route.as_deref(),
                Some("openai-oauth@openai-fox:gpt-5.4")
            );
            assert_eq!(*attempts.lock().unwrap(), ["openai-otter"]);
        });
    });
}

#[test]
fn missing_or_excluded_pins_never_fallback() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            for label in ["missing", "openai-wolf"] {
                let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
                bind_fixture_account(
                    &provider,
                    &attempts,
                    label,
                    &[(label, "429 quota exhausted")],
                );
                let error = provider
                    .complete(&[], &[], "system", None)
                    .await
                    .err()
                    .unwrap();
                assert!(parse_failover_prompt_message(&error.to_string()).is_none());
                assert_eq!(
                    attempts.lock().unwrap().len(),
                    usize::from(label != "missing")
                );
                assert_eq!(provider.oauth_account_label().as_deref(), Some(label));
                assert_eq!(
                    auth::codex::active_account_label().as_deref(),
                    Some("openai-otter")
                );
            }
        });
    });
}

#[test]
fn timer_target_revalidation_rejects_deleted_excluded_and_cooled_accounts() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let (_provider, _attempts, _cleanup) = account_routing_fixture(&[]);
        let route = "openai-oauth@openai-fox:gpt-5.4";
        assert!(MultiProvider::is_failover_route_pool_approved(route));
        let mut pool = crate::auth::account_pool::AccountPool::load();
        pool.members.retain(|member| member != "openai:openai-fox");
        pool.excluded.push("openai:openai-fox".into());
        pool.save().unwrap();
        assert!(!MultiProvider::is_failover_route_pool_approved(route));
        pool.excluded.retain(|member| member != "openai:openai-fox");
        pool.save().unwrap();
        super::models::record_provider_unavailable_for_account_label(
            "openai",
            Some("openai-fox"),
            "429 quota exhausted",
        );
        assert!(!MultiProvider::is_failover_route_pool_approved(route));
        super::models::clear_openai_provider_unavailability_for_account_label(Some("openai-fox"));
        auth::codex::remove_account("openai-fox").unwrap();
        assert!(!MultiProvider::is_failover_route_pool_approved(route));
        assert!(!MultiProvider::is_failover_route_pool_approved(
            "openai-oauth:gpt-5.4"
        ));
        assert!(!MultiProvider::is_failover_route_pool_approved(
            "openai-api:gpt-5.4"
        ));
    });
}
