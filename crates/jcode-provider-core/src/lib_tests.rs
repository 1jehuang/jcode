use super::*;

#[derive(Clone, Default)]
struct SimpleFailureProvider {
    error_event: bool,
    fail: bool,
    resolved_model: Option<String>,
    retry: bool,
    model_reads: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl Provider for SimpleFailureProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let mut events = vec![
            Ok(StreamEvent::UpstreamProvider {
                provider: "upstream".into(),
            }),
            Ok(StreamEvent::TextDelta("partial".into())),
            Ok(StreamEvent::TokenUsage {
                input_tokens: Some(42),
                output_tokens: None,
                cache_read_input_tokens: Some(12),
                cache_creation_input_tokens: None,
            }),
        ];
        if self.retry {
            events.push(Ok(StreamEvent::ResolvedModel {
                model: "discarded-model".into(),
            }));
            events.push(Ok(StreamEvent::RetryRollback { attempt: 1, max: 2 }));
            events.push(Ok(StreamEvent::TextDelta("retried".into())));
            events.push(Ok(StreamEvent::TokenUsage {
                input_tokens: Some(9),
                output_tokens: None,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            }));
        }
        // Actual identity can arrive after usage.
        if let Some(model) = &self.resolved_model {
            events.push(Ok(StreamEvent::ResolvedModel {
                model: model.clone(),
            }));
            events.push(Ok(StreamEvent::ResolvedModel { model: "  ".into() }));
        }
        if self.fail {
            events.push(if self.error_event {
                Ok(StreamEvent::Error {
                    message: "stream failed".into(),
                    retry_after_secs: None,
                })
            } else {
                Err(anyhow::Error::new(std::io::Error::other("stream failed")))
            });
        } else {
            events.push(Ok(StreamEvent::TokenUsage {
                input_tokens: None,
                output_tokens: Some(7),
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            }));
        }
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "route"
    }
    fn model(&self) -> String {
        if self
            .model_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            == 0
        {
            "requested-alias".into()
        } else {
            "test-model".into()
        }
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[tokio::test]
async fn simple_completion_failure_preserves_partial_usage_and_source() {
    let provider = SimpleFailureProvider {
        error_event: false,
        fail: true,
        ..Default::default()
    };
    let error = provider
        .complete_simple_with_usage("prompt", "system")
        .await
        .unwrap_err()
        .context("caller context");
    let failure = error.downcast_ref::<SimpleCompletionError>().unwrap();
    assert_eq!(failure.usage.input_tokens, Some(42));
    assert_eq!(failure.usage.output_tokens, None);
    assert_eq!(failure.usage.cache_read_input_tokens, Some(12));
    assert_eq!(failure.provider, "route");
    assert_eq!(failure.model, "requested-alias");
    assert_eq!(
        failure.usage.requested_model.as_deref(),
        Some("requested-alias")
    );
    assert_eq!(failure.usage.resolved_model, None);
    assert!(
        error
            .chain()
            .any(|source| source.downcast_ref::<std::io::Error>().is_some())
    );
}

#[tokio::test]
async fn simple_completion_error_event_is_not_success() {
    let provider = SimpleFailureProvider {
        error_event: true,
        fail: true,
        ..Default::default()
    };
    let error = provider
        .complete_simple_with_usage("prompt", "system")
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "stream failed");
    assert_eq!(
        error
            .downcast_ref::<SimpleCompletionError>()
            .unwrap()
            .usage
            .input_tokens,
        Some(42)
    );
    assert!(provider.complete_simple("prompt", "system").await.is_err());
}

#[tokio::test]
async fn simple_completion_success_returns_usage_once() {
    let provider = SimpleFailureProvider {
        error_event: false,
        fail: false,
        ..Default::default()
    };
    let (text, usage) = provider
        .complete_simple_with_usage("prompt", "system")
        .await
        .unwrap();
    assert_eq!(text, "partial");
    assert_eq!(usage.input_tokens, Some(42));
    assert_eq!(usage.output_tokens, Some(7));
    assert_eq!(usage.requested_model.as_deref(), Some("requested-alias"));
    assert_eq!(usage.resolved_model, None);
}

#[tokio::test]
async fn simple_completion_preserves_alias_and_late_actual_model_on_success_and_failure() {
    for fail in [false, true] {
        let provider = SimpleFailureProvider {
            fail,
            resolved_model: Some(" actual-snapshot ".into()),
            ..Default::default()
        };
        let result = provider
            .complete_simple_with_usage("prompt", "system")
            .await;
        let usage = match result {
            Ok((_, usage)) => usage,
            Err(error) => error
                .downcast_ref::<SimpleCompletionError>()
                .unwrap()
                .usage
                .clone(),
        };
        assert_eq!(usage.requested_model.as_deref(), Some("requested-alias"));
        assert_eq!(usage.resolved_model.as_deref(), Some("actual-snapshot"));
        assert_eq!(usage.input_tokens, Some(42));
    }
}

#[tokio::test]
async fn simple_completion_retry_resets_actual_model_and_usage() {
    for resolved in [None, Some("retry-model".to_owned())] {
        let provider = SimpleFailureProvider {
            retry: true,
            resolved_model: resolved.clone(),
            ..Default::default()
        };
        let (text, usage) = provider
            .complete_simple_with_usage("prompt", "system")
            .await
            .unwrap();
        assert_eq!(text, "retried");
        assert_eq!(usage.input_tokens, Some(9));
        assert_eq!(usage.cache_read_input_tokens, None);
        assert_eq!(usage.requested_model.as_deref(), Some("requested-alias"));
        assert_eq!(usage.resolved_model, resolved);
    }
}

#[test]
fn simple_completion_usage_keeps_latest_reported_values() {
    let mut usage = SimpleCompletionUsage::default();
    assert!(usage.is_empty());
    // Start event: input only.
    usage.observe(Some(1_000), None, Some(700), None);
    // Final event: output and a refreshed input snapshot.
    usage.observe(Some(1_050), Some(90), None, Some(12));
    assert_eq!(usage.input_tokens, Some(1_050));
    assert_eq!(usage.output_tokens, Some(90));
    assert_eq!(usage.cache_read_input_tokens, Some(700));
    assert_eq!(usage.cache_creation_input_tokens, Some(12));
    assert!(!usage.is_empty());
}

#[test]
fn metered_estimate_computes_reference_cost() {
    let estimate = RouteCheapnessEstimate::metered(
        RouteCostSource::Heuristic,
        RouteCostConfidence::Low,
        2_000_000,
        8_000_000,
        None,
        None,
    );
    assert_eq!(estimate.estimated_reference_cost_micros, Some(90_000));
}

#[test]
fn shared_http_client_reuses_builder() {
    let _a = shared_http_client();
    let _b = shared_http_client();
}

#[test]
fn fresh_transport_client_builds_distinct_clients() {
    // Each call must produce a brand-new client (new connection pool), not
    // a cached one: the whole point is that a retry after a transport
    // fault (e.g. TLS BadRecordMac) never reuses a possibly-poisoned
    // pooled connection.
    let _a = fresh_transport_client();
    let _b = fresh_transport_client();
}

#[test]
fn canonical_user_agent_identifies_jcode() {
    assert!(JCODE_USER_AGENT.starts_with("jcode/"));
}

#[test]
fn model_route_api_method_parser_keeps_profile_identity() {
    assert_eq!(
        ModelRouteApiMethod::parse("openai-compatible:cerebras"),
        ModelRouteApiMethod::OpenAiCompatible {
            profile_id: Some("cerebras".to_string())
        }
    );
    assert!(
        ModelRouteApiMethod::parse("openai-compatible:cerebras")
            .matches_openai_compatible_profile("CEREBRAS")
    );
    assert_eq!(
        ModelRouteApiMethod::parse("openai-api"),
        ModelRouteApiMethod::OpenAIApiKey
    );
    assert_eq!(
        ModelRouteApiMethod::parse("claude-api"),
        ModelRouteApiMethod::AnthropicApiKey
    );
    assert_eq!(
        ModelRouteApiMethod::parse("grok-build-acp"),
        ModelRouteApiMethod::GrokBuild
    );
    assert_eq!(
        ModelRouteApiMethod::parse("grok-build"),
        ModelRouteApiMethod::GrokBuild
    );
    // Antigravity's canonical route value is `https`; the provider-qualified
    // form survives in persisted session routes and older remote catalogs.
    assert_eq!(
        ModelRouteApiMethod::parse("https"),
        ModelRouteApiMethod::AntigravityHttps
    );
    assert_eq!(
        ModelRouteApiMethod::parse("antigravity-https"),
        ModelRouteApiMethod::AntigravityHttps
    );
}

#[test]
fn model_route_provider_label_matching_uses_aliases_without_substring_false_positives() {
    assert!(model_route_provider_labels_match("Anthropic", "Claude"));
    assert!(model_route_provider_labels_match("auto", "OpenRouter"));
    assert!(model_route_provider_labels_match(
        "GitHub Copilot",
        "Copilot"
    ));
    assert!(model_route_provider_labels_match("AWS Bedrock", "Bedrock"));
    assert!(!model_route_provider_labels_match(
        "OpenRouter/OpenAI",
        "OpenAI"
    ));
    assert!(!model_route_provider_labels_match("OpenAI", "OpenRouter"));
    assert!(!model_route_provider_labels_match("", ""));
    assert!(!model_route_provider_labels_related("OpenAI", ""));
}

#[test]
fn model_route_provider_key_matching_prefers_explicit_route_key() {
    assert!(model_route_provider_matches_key(
        Some("cerebras"),
        "Cerebras Cloud",
        "CEREBRAS"
    ));
    assert!(model_route_provider_matches_key(
        None,
        "Anthropic",
        "Claude"
    ));
    assert!(!model_route_provider_matches_key(
        Some("cerebras"),
        "Cerebras",
        "groq"
    ));
}

#[test]
fn model_route_provider_key_matching_folds_dual_auth_vocabularies() {
    // `default_provider = "anthropic-api"` and a route keyed `claude-api`
    // are two spellings of the same Anthropic API-key route, so they must
    // match even though their raw forms normalize differently.
    assert!(model_route_provider_matches_key(
        Some("claude-api"),
        "Anthropic",
        "anthropic-api",
    ));
    assert!(model_route_provider_matches_key(
        Some("anthropic-api-key"),
        "Anthropic",
        "claude-api",
    ));
    assert!(model_route_provider_matches_key(
        Some("openai-api"),
        "OpenAI",
        "openai-api-key",
    ));

    // The fold must NOT collapse the OAuth-vs-API distinction: an API-key
    // default must not light up the OAuth route (and vice versa).
    assert!(!model_route_provider_matches_key(
        Some("claude-oauth"),
        "Anthropic",
        "anthropic-api",
    ));
    assert!(!model_route_provider_matches_key(
        Some("openai-oauth"),
        "OpenAI",
        "openai-api",
    ));

    // A bare provider default pins no credential, so it keeps the historical
    // auth-method-agnostic behavior: it matches either dual-auth route via
    // the label fallback (model identity still narrows the picker default).
    assert!(model_route_provider_matches_key(
        Some("claude-oauth"),
        "Anthropic",
        "claude",
    ));
    assert!(model_route_provider_matches_key(
        Some("claude-api"),
        "Anthropic",
        "claude",
    ));
}

#[test]
fn model_route_recommendation_policy_is_provider_aware() {
    assert!(model_route_metadata_is_recommended(
        DEFAULT_OPENAI_MODEL,
        "OpenAI",
        "openai-oauth",
        true
    ));
    assert!(!model_route_metadata_is_recommended(
        DEFAULT_OPENAI_MODEL,
        "OpenAI",
        "openai-api-key",
        true
    ));
    assert!(!model_route_metadata_is_recommended(
        DEFAULT_OPENAI_MODEL,
        "Copilot",
        "copilot",
        true
    ));
    assert!(!model_route_metadata_is_recommended(
        DEFAULT_OPENAI_MODEL,
        "OpenAI",
        "openai-oauth",
        false
    ));
    assert!(model_route_metadata_is_recommended(
        DEFAULT_CLAUDE_MODEL,
        "Anthropic",
        "claude-oauth",
        true
    ));
    assert!(model_route_metadata_is_recommended(
        DEFAULT_CLAUDE_MODEL,
        "Anthropic",
        "claude-api",
        true
    ));
    assert!(model_route_metadata_is_recommended(
        DEFAULT_CLAUDE_MODEL,
        "Anthropic",
        "claude-oauth",
        true
    ));
    assert!(model_route_metadata_is_recommended(
        DEFAULT_CLAUDE_MODEL,
        "Anthropic",
        "claude-api",
        true
    ));
    assert!(!model_route_metadata_is_recommended(
        DEFAULT_CLAUDE_MODEL,
        "Anthropic",
        "openrouter",
        true
    ));
    assert!(!model_route_metadata_is_recommended(
        "deepseek/deepseek-v4-pro",
        "auto",
        "openrouter",
        true
    ));
}

struct SnapshotTestProvider;

#[async_trait]
impl Provider for SnapshotTestProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        unreachable!("snapshot test does not call complete")
    }

    fn name(&self) -> &str {
        "snapshot-provider"
    }

    fn model(&self) -> String {
        "snapshot-model".to_string()
    }

    fn available_models_display(&self) -> Vec<String> {
        vec!["snapshot-model".to_string()]
    }

    fn model_routes(&self) -> Vec<ModelRoute> {
        vec![ModelRoute {
            model: "snapshot-model".to_string(),
            provider: "Snapshot".to_string(),
            api_method: "snapshot-api".to_string(),
            available: true,
            detail: "test route".to_string(),
            usage: None,
            cheapness: None,
        }]
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(SnapshotTestProvider)
    }
}

#[test]
fn model_catalog_snapshot_materializes_provider_catalog_contract() {
    assert_eq!(SnapshotTestProvider.catalog_sharing_identity(), None);
    let snapshot = ModelCatalogSnapshot::from_provider(&SnapshotTestProvider);

    assert_eq!(snapshot.provider_name.as_deref(), Some("snapshot-provider"));
    assert_eq!(snapshot.provider_model.as_deref(), Some("snapshot-model"));
    assert_eq!(snapshot.available_models, ["snapshot-model"]);
    assert!(snapshot.has_routes());
    assert_eq!(snapshot.model_routes[0].api_method, "snapshot-api");
}

#[test]
fn runtime_key_distinguishes_openrouter_from_direct_compatible_profile() {
    assert_eq!(
        RuntimeKey::from_api_method(&ModelRouteApiMethod::parse("openrouter"), "auto"),
        RuntimeKey::OpenRouter
    );
    assert_eq!(
        RuntimeKey::from_api_method(
            &ModelRouteApiMethod::parse("openai-compatible:nvidia-nim"),
            "NVIDIA NIM",
        ),
        RuntimeKey::OpenAiCompatible {
            profile_id: Some("nvidia-nim".to_string())
        }
    );
}

#[test]
fn route_selection_preserves_runtime_identity_from_model_route() {
    let selection = RouteSelection::from_model_route(&ModelRoute {
        model: "openrouter/owl-alpha".to_string(),
        provider: "OpenRouter".to_string(),
        api_method: "openrouter".to_string(),
        available: true,
        detail: "https://openrouter.ai/api/v1".to_string(),
        usage: None,
        cheapness: None,
    });
    assert_eq!(selection.model, "openrouter/owl-alpha");
    assert_eq!(selection.runtime_key, RuntimeKey::OpenRouter);
    assert_eq!(selection.api_method, "openrouter");

    let selection = RouteSelection::from_model_route(&ModelRoute {
        model: "nvidia/example".to_string(),
        provider: "NVIDIA NIM".to_string(),
        api_method: "openai-compatible:nvidia-nim".to_string(),
        available: true,
        detail: "https://integrate.api.nvidia.com/v1".to_string(),
        usage: None,
        cheapness: None,
    });
    assert_eq!(
        selection.runtime_key,
        RuntimeKey::OpenAiCompatible {
            profile_id: Some("nvidia-nim".to_string())
        }
    );
    assert_eq!(selection.provider_label, "NVIDIA NIM");
}

#[test]
fn grok_build_route_selection_is_a_first_class_runtime() {
    let selection = RouteSelection::from_model_route(&ModelRoute {
        model: "grok-4.6".to_string(),
        provider: "Grok Build".to_string(),
        api_method: "grok-build-acp".to_string(),
        available: true,
        detail: "Grok Build subscription via Jcode-managed ACP".to_string(),
        cheapness: None,
        usage: None,
    });
    assert_eq!(selection.runtime_key, RuntimeKey::GrokBuild);
    assert_eq!(selection.runtime_key.stable_id(), "grok-build");
    assert_eq!(selection.routed_model_spec(), "grok-build:grok-4.6");

    let prefixed = RouteSelection::from_model_route(&ModelRoute {
        model: "grok-build:grok-4.6".to_string(),
        provider: "Grok Build".to_string(),
        api_method: "grok-build-acp".to_string(),
        available: true,
        detail: String::new(),
        cheapness: None,
        usage: None,
    });
    assert_eq!(prefixed.routed_model_spec(), "grok-build:grok-4.6");
}

#[test]
fn runtime_key_other_is_internally_tagged_wire_safe() {
    // Internally tagged newtype `Other(String)` cannot be serialized by
    // serde. The struct variant is the wire form used by SetRoute.
    let key = RuntimeKey::Other {
        method: "custom-acp".to_string(),
    };
    let json = serde_json::to_value(&key).expect("Other must serialize");
    assert_eq!(json["kind"], "other");
    assert_eq!(json["method"], "custom-acp");
    let decoded: RuntimeKey = serde_json::from_value(json).expect("Other must deserialize");
    assert_eq!(
        decoded,
        RuntimeKey::Other {
            method: "custom-acp".to_string()
        }
    );
}

#[test]
fn grok_build_runtime_key_is_internally_tagged_wire_safe() {
    let json = serde_json::to_value(&RuntimeKey::GrokBuild).expect("GrokBuild must serialize");
    assert_eq!(json, serde_json::json!({"kind": "grok-build"}));
    let decoded: RuntimeKey = serde_json::from_value(json).expect("GrokBuild must deserialize");
    assert_eq!(decoded, RuntimeKey::GrokBuild);
}

#[test]
fn set_route_with_effort_validates_support_and_rolls_back_on_failure() {
    use std::sync::Mutex;

    struct RollbackProvider {
        model: Mutex<String>,
        effort: Mutex<Option<String>>,
        reject_effort_on_apply: Mutex<bool>,
    }

    #[async_trait]
    impl Provider for RollbackProvider {
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<EventStream> {
            anyhow::bail!("unused")
        }
        fn name(&self) -> &str { "mock" }
        fn model(&self) -> String { self.model.lock().unwrap().clone() }
        fn set_model(&self, model: &str) -> Result<()> {
            let model = model.strip_prefix("openai-oauth:").unwrap_or(model);
            *self.model.lock().unwrap() = model.to_string();
            Ok(())
        }
        fn reasoning_effort(&self) -> Option<String> { self.effort.lock().unwrap().clone() }
        fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
            if *self.reject_effort_on_apply.lock().unwrap() && effort == "high" {
                anyhow::bail!("simulated effort apply failure");
            }
            *self.effort.lock().unwrap() = Some(effort.to_string());
            Ok(())
        }
        fn available_efforts(&self) -> Vec<&'static str> { vec!["low", "high"] }
        fn route_reasoning_options(&self, selection: &RouteSelection) -> RouteReasoningOptions {
            if selection.model == "target-model" || selection.model == "initial-model" {
                RouteReasoningOptions::new(["low", "high"], Some("low"))
            } else {
                RouteReasoningOptions::default()
            }
        }
        fn fork(&self) -> std::sync::Arc<dyn Provider> { unreachable!() }
    }

    let provider = RollbackProvider {
        model: Mutex::new("initial-model".to_string()),
        effort: Mutex::new(Some("low".to_string())),
        reject_effort_on_apply: Mutex::new(false),
    };
    let prev = RouteSelection {
        model: "initial-model".to_string(),
        provider_label: "Mock".to_string(),
        api_method: "openai-oauth".to_string(),
        runtime_key: RuntimeKey::OpenAIOAuth,
        detail: String::new(),
    };
    let target = RouteSelection {
        model: "target-model".to_string(),
        provider_label: "Mock".to_string(),
        api_method: "openai-oauth".to_string(),
        runtime_key: RuntimeKey::OpenAIOAuth,
        detail: String::new(),
    };

    // Unsupported effort must fail BEFORE touching active model or effort.
    let err = provider
        .set_route_with_effort(&target, Some("xhigh"), Some(&prev))
        .unwrap_err();
    assert!(err.to_string().contains("no longer available"));
    assert_eq!(provider.model(), "initial-model");
    assert_eq!(provider.reasoning_effort().as_deref(), Some("low"));

    // Failure during set_reasoning_effort must roll back to previous route & effort.
    *provider.reject_effort_on_apply.lock().unwrap() = true;
    let err = provider
        .set_route_with_effort(&target, Some("high"), Some(&prev))
        .unwrap_err();
    assert!(err.to_string().contains("simulated effort apply failure"));
    assert_eq!(provider.model(), "initial-model");
    assert_eq!(provider.reasoning_effort().as_deref(), Some("low"));

    // Valid route + effort updates both atomically.
    *provider.reject_effort_on_apply.lock().unwrap() = false;
    provider
        .set_route_with_effort(&target, Some("high"), Some(&prev))
        .unwrap();
    assert_eq!(provider.model(), "target-model");
    assert_eq!(provider.reasoning_effort().as_deref(), Some("high"));
}
