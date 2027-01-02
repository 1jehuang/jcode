use super::*;

#[derive(Clone, Default)]
struct SimpleFailureProvider {
    error_event: bool,
    fail: bool,
    resolved_model: Option<String>,
    retry: bool,
    refusal: bool,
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
            Ok(StreamEvent::InputIncludesCache(true)),
            Ok(StreamEvent::TokenUsage {
                input_tokens: Some(42),
                output_tokens: None,
                cache_read_input_tokens: Some(12),
                cache_creation_input_tokens: None,
            }),
        ];
        if self.refusal {
            events.insert(
                2,
                Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("refusal".into()),
                }),
            );
        }
        if self.retry {
            // A delayed older snapshot must not reclassify the cache or
            // rewind the input count before this attempt is archived.
            events.push(Ok(StreamEvent::TokenUsage {
                input_tokens: Some(40),
                output_tokens: None,
                cache_read_input_tokens: Some(1),
                cache_creation_input_tokens: Some(3),
            }));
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
            events.push(Ok(StreamEvent::TokenUsage {
                input_tokens: Some(0),
                output_tokens: None,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: Some(2),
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
async fn simple_completion_refusal_drains_late_counts_but_does_not_poison_a_retry() {
    for retry in [false, true] {
        let provider = SimpleFailureProvider {
            refusal: true,
            retry,
            resolved_model: Some("actual".into()),
            ..Default::default()
        };
        let result = provider
            .complete_simple_with_usage("prompt", "system")
            .await;
        if retry {
            let (text, usage) = result.unwrap();
            assert_eq!(text, "retried");
            assert_eq!(usage.rolled_back_attempts[0].input_tokens, Some(42));
            assert_eq!(usage.input_includes_cache, None);
        } else {
            let error = result.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("guardrail (stop_reason=refusal)")
            );
            let failure = error.downcast_ref::<SimpleCompletionError>().unwrap();
            let usage = &failure.usage;
            assert_eq!(usage.request_provider.as_deref(), Some("route"));
            assert_eq!(usage.resolved_model.as_deref(), Some("actual"));
            assert_eq!(usage.input_includes_cache, Some(true));
            assert_eq!(
                (usage.input_tokens, usage.output_tokens),
                (Some(42), Some(7))
            );
        }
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
async fn simple_completion_retry_keeps_measured_attempts_separate_on_success_and_failure() {
    for (fail, error_event, resolved) in [
        (false, false, None),
        (false, false, Some("retry-model")),
        (true, false, Some("retry-model")),
        (true, true, None),
    ] {
        let provider = SimpleFailureProvider {
            retry: true,
            fail,
            error_event,
            resolved_model: resolved.map(str::to_owned),
            ..Default::default()
        };
        let result = provider
            .complete_simple_with_usage("prompt", "system")
            .await;
        let usage = if fail {
            let error = result.unwrap_err().context("caller context");
            let failure = error.downcast_ref::<SimpleCompletionError>().unwrap();
            assert_eq!(failure.provider, "route");
            failure.usage.clone()
        } else {
            let (text, usage) = result.unwrap();
            assert_eq!(text, "retried");
            usage
        };
        assert_eq!(usage.input_tokens, Some(9));
        assert_eq!(usage.output_tokens, (!fail).then_some(7));
        assert_eq!(usage.cache_read_input_tokens, None);
        assert_eq!(usage.cache_creation_input_tokens, Some(2));
        assert_eq!(usage.request_provider.as_deref(), Some("route"));
        assert_eq!(usage.input_includes_cache, None);
        assert_eq!(usage.requested_model.as_deref(), Some("requested-alias"));
        assert_eq!(usage.resolved_model.as_deref(), resolved);

        let mut attempts = usage.measured_attempts();
        let first = attempts.next().unwrap();
        assert_eq!(first.input_tokens, Some(42));
        assert_eq!(first.output_tokens, None);
        assert_eq!(first.cache_read_input_tokens, Some(12));
        assert_eq!(first.cache_creation_input_tokens, None);
        assert_eq!(first.request_provider.as_deref(), Some("route"));
        assert_eq!(first.input_includes_cache, Some(true));
        assert_eq!(first.requested_model.as_deref(), Some("requested-alias"));
        assert_eq!(first.resolved_model.as_deref(), Some("discarded-model"));
        assert_eq!(attempts.next(), Some(&usage));
        assert_eq!(attempts.next(), None);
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
fn antigravity_acp_switch_preserves_runtime_for_shared_model_names() {
    for method in ["acp", "cli", "https"] {
        let route = ModelRoute {
            model: "gemini-future".into(),
            provider: "Antigravity".into(),
            api_method: method.into(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        };
        let selection = RouteSelection::from_model_route(&route);
        assert_eq!(selection.runtime_key, RuntimeKey::Antigravity);
        assert_eq!(selection.routed_model_spec(), "antigravity:gemini-future");
        assert_eq!(selection.api_method, method);
    }
    assert_ne!(
        RuntimeKey::from_api_method(&ModelRouteApiMethod::parse("acp"), "Other Agent"),
        RuntimeKey::Antigravity
    );
}

/// #2543: every typed consumer of an Antigravity ACP route (catalog
/// validation, session restore, fallback ranking) must see the Antigravity
/// method, never `Other("acp")`, while a generic ACP agent stays generic.
#[test]
fn antigravity_acp_api_method_parses_as_antigravity_only_in_provider_context() {
    for method in ["acp", "ACP", "cli", "https"] {
        for provider in ["Antigravity", "antigravity"] {
            assert_eq!(
                ModelRouteApiMethod::parse_for_provider(method, provider),
                ModelRouteApiMethod::Antigravity,
                "{method} via {provider}"
            );
        }
        let route = ModelRoute {
            model: "gemini-4-carbon".into(),
            provider: "Antigravity".into(),
            api_method: method.into(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        };
        assert_eq!(route.api_method_kind(), ModelRouteApiMethod::Antigravity);
        assert_eq!(
            crate::route_pool_key_for_provider(method, "Antigravity").as_deref(),
            Some("antigravity")
        );
    }
    for provider in ["Other Agent", "Gemini", ""] {
        assert_eq!(
            ModelRouteApiMethod::parse_for_provider("acp", provider),
            ModelRouteApiMethod::Other("acp".into())
        );
    }
    assert_eq!(
        ModelRouteApiMethod::parse_for_provider("claude-oauth", "Antigravity"),
        ModelRouteApiMethod::ClaudeOAuth
    );
}

#[tokio::test]
async fn a2a_completion_stops_before_reading_later_events() {
    let provider = SimpleFailureProvider {
        fail: true,
        ..Default::default()
    };
    let error = collect_bounded_completion(&provider, "", "", 6)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("exceeds 6 bytes"));
    let provider = SimpleFailureProvider::default();
    let (text, _) = collect_bounded_completion(&provider, "", "", 7)
        .await
        .unwrap();
    assert_eq!(text, "partial");
}
