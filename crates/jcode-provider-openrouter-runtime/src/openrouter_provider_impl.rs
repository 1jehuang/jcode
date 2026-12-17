use super::opencode_go_responses::model_uses_responses_api;
use super::openrouter_sse_stream::run_stream_with_retries;
use super::*;
use jcode_base::provider::{ModelCatalogRefreshSummary, summarize_model_catalog_refresh};

fn canonical_input_parts(request: &Value) -> (&[Value], Option<&Value>, Option<&Value>, usize) {
    let items = request
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let system = items
        .first()
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("system"));
    let tools = request.get("tools");
    let count = tools.and_then(Value::as_array).map(Vec::len).unwrap_or(0);
    (items, system, tools, count)
}

use display_routes_impl::append_swarm_sentinels;

#[async_trait]
impl Provider for OpenRouterProvider {
    fn runtime_display_name(&self) -> String {
        OpenRouterProvider::runtime_display_name(self)
    }

    fn supports_provider_routing_features(&self) -> bool {
        OpenRouterProvider::supports_provider_routing_features(self)
    }

    fn direct_openai_compatible_route_parts(&self) -> Option<(String, String, String)> {
        OpenRouterProvider::direct_openai_compatible_route_parts(self)
    }

    fn explicit_provider_pin_for_current_model(&self) -> Option<String> {
        OpenRouterProvider::explicit_provider_pin_for_current_model(self)
    }

    fn maybe_schedule_endpoint_refresh_for_display(
        &self,
        model: &str,
        cache_age_secs: Option<u64>,
        context: &'static str,
    ) -> bool {
        OpenRouterProvider::maybe_schedule_endpoint_refresh_for_display(
            self,
            model,
            cache_age_secs,
            context,
        )
    }

    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let model = self.model.read().await.clone();
        // Direct callers can bypass MultiProvider. Check the exact model this
        // request will use before dispatching to Azure or a Responses adapter.
        if messages
            .iter()
            .flat_map(|message| &message.content)
            .any(|block| matches!(block, ContentBlock::Video { .. }))
            && !self.model_supports_video_input(&model)
        {
            return Err(jcode_base::message::video::unsupported(&model));
        }
        if self.profile_id.as_deref() == Some("muse-subscription") {
            jcode_base::auth::muse::ensure_enabled()?;
            let client = jcode_base::auth::muse::http_client()?;
            jcode_base::auth::muse::refresh_if_needed(&client).await?;
        }
        if self.builtin_azure {
            return self.complete_azure_responses(messages, tools, system).await;
        }
        let responses_api =
            model_uses_responses_api(&self.api_base, self.profile_id.as_deref(), &model);
        let model_key = Self::normalized_model_key(&self.model.read().await);
        let reasoning_effort = self.reasoning_effort();
        let thinking_override = Self::thinking_override();
        // Moonshot's dedicated Kimi coding endpoint enables thinking server-side
        // by default and rejects any assistant tool-call message that lacks
        // `reasoning_content`, even though its model id (`kimi-for-coding`) is
        // not a moonshotai/kimi-k2 model and the profile runs without OpenRouter
        // provider features (issue #322). We must attach `reasoning_content` to
        // those messages, but must NOT add the OpenRouter-specific top-level
        // `thinking` field (the endpoint already manages thinking itself), so
        // this is kept separate from `thinking_enabled`.
        let kimi_coding_endpoint = self.is_kimi_coding_endpoint(&model);
        let thinking_enabled = thinking_override.or_else(|| {
            if Self::is_kimi_model(&model) {
                Some(true)
            } else {
                None
            }
        });
        // DeepSeek-family models served through a direct OpenAI-compatible
        // profile can run thinking mode server-side. Their follow-up requests
        // must replay the `reasoning_content` returned with an assistant tool
        // call even though the route has no OpenRouter provider features
        // (issue #815). Unlike Kimi, this only unlocks stored reasoning: it does
        // not synthesize the field when the prior turn did not return one.
        let direct_deepseek_model =
            !self.supports_provider_features && Self::model_key_is_deepseek_family(&model_key);
        let allow_reasoning =
            (self.supports_provider_features || kimi_coding_endpoint || direct_deepseek_model)
                && thinking_enabled != Some(false);
        let include_reasoning_content = thinking_enabled == Some(true)
            || (allow_reasoning && Self::is_kimi_model(&model))
            || kimi_coding_endpoint;

        // Some OpenAI-compatible providers (e.g. Mistral) strictly enforce the
        // OpenAI schema and reject the non-standard `reasoning_content` message
        // field and top-level `thinking` request field with a 422 error
        // ("Extra inputs are not permitted"). Suppress both for those endpoints
        // regardless of any thinking override (issue #261).
        let strict_openai_schema =
            Self::strict_openai_schema_endpoint(self.profile_id.as_deref(), &self.api_base);
        let allow_reasoning = allow_reasoning && !strict_openai_schema;
        let include_reasoning_content = include_reasoning_content && !strict_openai_schema;
        let allow_image_input = self.supports_image_input();

        let mut effective_messages: Vec<Message> = messages.to_vec();
        let cache_supported = self.model_supports_cache(&model).await;
        let cache_control_added = if cache_supported {
            add_cache_breakpoint(&mut effective_messages)
        } else {
            false
        };

        let api_messages = jcode_provider_openrouter::request::build_chat_messages(
            &effective_messages,
            system,
            allow_reasoning,
            include_reasoning_content,
            allow_image_input,
        );

        // Build tools in OpenAI format
        let api_tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        // Prompt-visible. Approximate token cost for this field:
                        // t.description_token_estimate().
                        "description": t.description,
                        // Sanitized so bare `{"type":"object"}` MCP tool
                        // schemas do not 400 on strict endpoints (issue #446).
                        "parameters": jcode_provider_openrouter::request::sanitize_tool_parameters_schema(&t.input_schema),
                    }
                })
            })
            .collect();

        // Build request
        let mut request = serde_json::json!({
            "model": model,
            "messages": api_messages,
            "stream": true,
        });

        if !self.supports_provider_features {
            request["stream_options"] = serde_json::json!({
                "include_usage": true,
            });
        }

        // Per-model `max_output_tokens` from named-provider config overrides the
        // runtime default (opencode `limit.output` parity).
        let effective_max_tokens = self.max_output_tokens_for_key(&model_key);
        if let Some(max_tokens) = effective_max_tokens {
            request["max_tokens"] = serde_json::json!(max_tokens);
        }

        let sent_reasoning_config = reasoning_effort.as_deref().is_some_and(|effort| {
            let resolved = self.resolve_swarm_root_effort_for_request(effort);
            self.apply_resolved_reasoning_effort(&mut request, &resolved, strict_openai_schema)
        });

        if !api_tools.is_empty() {
            request["tools"] = serde_json::json!(api_tools);
            if self.profile_id.as_deref() != Some("fpt") && !self.api_base.contains("fptcloud.com")
            {
                request["tool_choice"] = serde_json::json!("auto");
            }
        }

        // Optional thinking override for OpenRouter (provider-specific).
        // Skip for strict OpenAI-schema endpoints (e.g. Mistral) which reject
        // the non-standard top-level `thinking` field with a 422 (issue #261).
        if let Some(enable) = thinking_enabled
            && !sent_reasoning_config
            && !strict_openai_schema
        {
            request["thinking"] = serde_json::json!({
                "type": if enable { "enabled" } else { "disabled" }
            });
        }

        // Add provider routing if configured and supported by backend.
        let mut provider_obj = None;
        if self.supports_provider_features {
            let routing = self.effective_routing(&model).await;
            if !routing.is_empty() {
                let mut obj = serde_json::json!({});
                if let Some(ref order) = routing.order {
                    obj["order"] = serde_json::json!(order);
                }
                if !routing.allow_fallbacks {
                    obj["allow_fallbacks"] = serde_json::json!(false);
                }
                if let Some(ref sort) = routing.sort {
                    obj["sort"] = serde_json::json!(sort);
                }
                if let Some(min_tp) = routing.preferred_min_throughput {
                    obj["preferred_min_throughput"] = serde_json::json!(min_tp);
                }
                if let Some(max_latency) = routing.preferred_max_latency {
                    obj["preferred_max_latency"] = serde_json::json!(max_latency);
                }
                if let Some(max_price) = routing.max_price {
                    obj["max_price"] = serde_json::json!(max_price);
                }
                if let Some(require_parameters) = routing.require_parameters {
                    obj["require_parameters"] = serde_json::json!(require_parameters);
                }
                provider_obj = Some(obj);
            }
        }

        if cache_control_added && self.supports_provider_features {
            let mut obj = provider_obj.unwrap_or_else(|| serde_json::json!({}));
            obj["require_parameters"] = serde_json::json!(true);
            provider_obj = Some(obj);
        }

        if let Some(obj) = provider_obj {
            request["provider"] = obj;
        }

        // Merge user-configured extra request-body fields last so they can
        // satisfy non-standard backend requirements (e.g. NVIDIA NIM
        // DeepSeek-V4 `chat_template_kwargs`) and intentionally override any
        // jcode-generated field with the same key (issue #341).
        if let Some(extra) = self.extra_body.as_ref()
            && let Some(request_obj) = request.as_object_mut()
        {
            for (key, value) in extra {
                request_obj.insert(key.clone(), value.clone());
            }
        }

        // OpenCode Go exposes a small model-specific subset through the
        // Responses API. Build that protocol after the generic chat request so
        // provider-only fields cannot leak into `/responses`; configured extra
        // body fields remain an intentional escape hatch and are merged last.
        if responses_api {
            // Responses requests must carry the same per-model settings the
            // chat request does: the swarm sentinel resolved through the
            // configured root effort and the map-aware wire value, plus the
            // per-model `max_output_tokens` override. Passing the stored rung
            // and the runtime default here dropped both for Responses models
            // (per-model reasoning maps and limits silently stopped applying).
            let resolved_effort = reasoning_effort
                .as_deref()
                .and_then(|effort| self.resolve_request_reasoning_effort(effort));
            let responses_max_tokens = self.max_output_tokens_for_key(&model_key);
            request = super::opencode_go_responses::build_request(
                &effective_messages,
                tools,
                system,
                &model,
                resolved_effort.as_deref(),
                responses_max_tokens,
                jcode_provider_openrouter::request::sanitize_tool_parameters_schema,
            );
            if let Some(extra) = self.extra_body.as_ref()
                && let Some(request_obj) = request.as_object_mut()
            {
                for (key, value) in extra {
                    request_obj.insert(key.clone(), value.clone());
                }
            }
        }

        let (message_items, system_value, tools_value, tool_count) =
            canonical_input_parts(&request);
        jcode_provider_core::fingerprint::log_provider_canonical_input(
            if self.supports_provider_features {
                "openrouter"
            } else {
                "openai-compatible"
            },
            &model,
            if responses_api {
                "responses"
            } else {
                "chat_completions"
            },
            &request,
            message_items,
            system_value,
            tools_value,
            Some(tool_count),
            &[
                ("cache_supported", cache_supported.to_string()),
                ("cache_control_added", cache_control_added.to_string()),
                ("thinking_enabled", format!("{:?}", thinking_enabled)),
                (
                    "provider_features",
                    self.supports_provider_features.to_string(),
                ),
            ],
        );

        // OpenRouter uses HTTPS/SSE transport only
        jcode_base::logging::info("OpenRouter transport: HTTPS (SSE)");

        let (tx, rx) = mpsc::channel::<Result<StreamEvent>>(100);
        let client = self.client.clone();
        let api_base = self.api_base.clone();
        let auth = (self.auth)()?;
        let send_openrouter_headers = self.send_openrouter_headers;
        let conversation_id = self.conversation_id.clone();
        let request_for_retries = request;
        let http_header_overrides = self.http_header_overrides.clone();
        let random_header_candidates = Arc::clone(&self.random_header_candidates);
        let random_header_rotation = Arc::clone(&self.random_header_rotation);
        // The stream records image-modality rejections under this model
        // string, and its consumers (runtime `supports_image_input` and the
        // `OpenRouterStream` provider-pin matching) compare against the bare
        // model id that `set_model` normalizes into state. The raw state
        // string can transiently carry a session-routing
        // `<profile>:<model>` prefix (right after session restore, before
        // `set_model` normalizes it, see #403); recording under that spelling
        // would never match the stripped lookups, so hand the stream the
        // same stripped form the lookups use.
        let model_for_stream = self.strip_session_profile_prefix(&model).to_string();
        let provider_pin = Arc::clone(&self.provider_pin);
        // Same capability scope `supports_image_input` looks up under: the
        // stream records rejections under the identical key the lookup uses.
        let capability_scope_key = self.capability_scope_key();

        tokio::spawn(async move {
            if tx
                .send(Ok(StreamEvent::ConnectionType {
                    connection: "https/sse".to_string(),
                }))
                .await
                .is_err()
            {
                return;
            }
            run_stream_with_retries(
                client,
                api_base,
                auth,
                send_openrouter_headers,
                http_header_overrides,
                random_header_candidates,
                random_header_rotation,
                conversation_id,
                request_for_retries,
                false,
                tx,
                provider_pin,
                model_for_stream,
                responses_api,
                capability_scope_key,
            )
            .await;
        });

        Ok(Box::pin(ReceiverStream::new(rx)))
    }

    fn name(&self) -> &str {
        "openrouter"
    }

    fn capability_scope(&self) -> Option<String> {
        Some(self.capability_scope_key())
    }

    fn display_name(&self) -> String {
        self.runtime_display_name()
    }

    fn model(&self) -> String {
        self.model
            .try_read()
            .map(|m| m.clone())
            .unwrap_or_else(|_| DEFAULT_MODEL.to_string())
    }

    fn supports_image_input(&self) -> bool {
        let raw_model = self.model();
        let stripped_model = self.strip_session_profile_prefix(&raw_model).trim();
        let model_id = stripped_model.to_ascii_lowercase();
        // A recorded runtime rejection (this endpoint/model answered "no
        // image input" earlier, see `jcode_provider_core::image_capability`)
        // is authoritative over the optimistic direct-endpoint default below,
        // so follow-up requests filter images at build time. The lookup key is
        // the same capability scope the streaming retry loop records under
        // (profile id or endpoint base), so a rejection on one OpenAI-compatible
        // profile never suppresses images for another profile serving the same
        // model name. Rejection records preserve the exact model id spelling
        // (case-sensitive), so the lookup uses the trimmed original id, not
        // the lowercased form the static catalog tables key on.
        if jcode_provider_core::image_capability::image_input_rejected(
            &self.capability_scope_key(),
            stripped_model,
        ) {
            return false;
        }
        if let Some(supports_images) = self.static_image_input_support.get(&model_id) {
            return *supports_images;
        }
        // The direct DeepSeek Flash aliases accept image_url parts (#1221).
        // Keep Pro and unverified models text-only, and let explicit per-model
        // input configuration above override this narrow built-in allowlist.
        if self
            .profile_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case("deepseek"))
        {
            return matches!(
                model_id.as_str(),
                "deepseek-flash" | "deepseek-v4-flash" | "deepseek-v4-flash-vision-exp"
            );
        }
        if Self::profile_rejects_image_input(self.profile_id.as_deref()) {
            return false;
        }

        // The catalog already states which modalities each model accepts, so
        // honour that before falling back to a per-provider guess. Without this
        // a vision-capable model on the native OpenRouter route is clamped to
        // text even though the provider advertised image input for it.
        if self.catalog_input_support(&model_id, "image") == Some(true) {
            return true;
        }

        // Direct OpenAI-compatible local providers such as Ollama and LM Studio
        // document image content support on /v1/chat/completions. We already
        // serialize image blocks using OpenAI's image_url content-part shape in
        // complete(), so advertise support for direct compatibility profiles.
        // Keep the legacy OpenRouter aggregator behavior unchanged here because
        // image availability is model/provider-route dependent there.
        !self.supports_provider_features
    }

    fn supports_video_input(&self) -> bool {
        self.model_supports_video_input(&self.model())
    }

    fn set_model(&self, model: &str) -> Result<()> {
        // OpenRouter accepts any model ID - validation happens at API call time
        // This allows using any model without needing to pre-fetch the list
        let trimmed = model.trim();
        if trimmed.is_empty() {
            anyhow::bail!("OpenRouter/OpenAI-compatible model cannot be empty");
        }

        // Session restore persists the model as `<provider-key>:<model>` so the
        // right slot can be reconstructed (see
        // `MultiProvider::model_switch_request_for_session_*`). `MultiProvider`
        // strips this prefix when routing, but the standalone `OpenRouterProvider`
        // used for a named OpenAI-compatible profile does not, so the prefixed
        // string would leak to the upstream API and be rejected as an invalid
        // model id. Normalize the session-routing prefix back to the bare model
        // id here, while leaving built-in routing prefixes (claude:, openai:, ...)
        // untouched so cross-provider switches from a saved session still work.
        let trimmed = self.strip_session_profile_prefix(trimmed);

        // The picker sends the display-name alias (from `models[].display_name`)
        // back through `set_model`. Resolve it to the raw upstream id so the
        // API request uses the identifier the endpoint actually expects.
        let trimmed = self.resolve_display_name_to_id(trimmed);

        let (model_id, provider) = if self.supports_provider_features {
            let (model_id, provider) = parse_model_spec(&trimmed);
            let model_id = if provider.is_some() {
                jcode_base::provider::openrouter_catalog_model_id(&model_id).unwrap_or(model_id)
            } else {
                model_id
            };
            (model_id, provider)
        } else {
            // Generic OpenAI-compatible backends often use arbitrary model IDs.
            // Only real OpenRouter supports the model@provider pin syntax, so
            // preserve the caller's model string exactly for custom endpoints.
            (trimmed.to_string(), None)
        };
        if let Some(profile_id) = self.profile_id.as_deref()
            && !jcode_base::provider_catalog::openai_compatible_profile_model_supports_chat(
                profile_id, &model_id,
            )
        {
            anyhow::bail!(
                "Model '{}' is listed by the provider catalog but is not currently usable for chat completions through this direct provider. Choose another model from `/model`.",
                model_id
            );
        }
        let mut current = self
            .model
            .try_write()
            .map_err(|_| anyhow::anyhow!("Cannot change model while a request is in progress"))?;
        *current = model_id.clone();
        drop(current);

        if self.supports_provider_features {
            if let Some(provider) = provider {
                self.set_explicit_pin(&model_id, provider);
            } else {
                self.clear_pin_if_model_changed(&model_id, true);
            }
        } else {
            self.clear_pin_if_model_changed(&model_id, true);
        }

        if (self.builtin_azure
            || Self::profile_supports_openai_reasoning_effort(self.profile_id.as_deref()))
            || self
                .model_reasoning_config()
                .and_then(|config| config.1.as_ref())
                .is_some()
            || self.model_reasoning_map().is_some()
            // A per-model `reasoning = true` also enables the effort ladder
            // (see `supports_openai_reasoning_effort`), so a switch to this
            // model must re-resolve the configured effort too. Without this
            // arm, a model configured with `reasoning = true` but no explicit
            // `reasoning_effort` keeps whatever the previous model left in
            // `reasoning_effort` instead of the configured default.
            || self
                .model_reasoning_override_for_key(&self.model_key_snapshot())
                .is_some()
        {
            let configured = self.configured_effort_for_model();
            if let Ok(mut effort) = self.reasoning_effort.try_write() {
                *effort = configured;
            }
        }

        let stored_effort = self
            .reasoning_effort
            .try_read()
            .ok()
            .and_then(|effort| effort.clone());
        if let Some(stored_effort) = stored_effort
            && !jcode_base::prompt::is_swarm_effort(&stored_effort)
            && !self.available_efforts().contains(&stored_effort.as_str())
            && let Ok(mut effort) = self.reasoning_effort.try_write()
        {
            *effort = None;
        }

        Ok(())
    }

    fn reasoning_effort(&self) -> Option<String> {
        if !self.supports_any_reasoning_effort() {
            return None;
        }
        self.reasoning_effort
            .try_read()
            .ok()
            .and_then(|effort| effort.clone())
    }

    fn effective_reasoning_effort(&self) -> Option<String> {
        self.reasoning_effort()
            .or_else(|| self.extra_body_reasoning_effort())
    }

    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        if !self.supports_any_reasoning_effort() {
            anyhow::bail!(
                "Reasoning effort is not supported by the current model/profile. It works for OpenRouter, DeepSeek-family and GPT-family reasoning models, and profiles with supports_reasoning_effort = true."
            );
        }
        let requested = effort.trim().to_ascii_lowercase();
        let mut accepted = self.available_efforts().contains(&requested.as_str());
        if !self.supports_deepseek_reasoning_effort()
            && !self.supports_openai_reasoning_effort()
            && requested == "max"
        {
            accepted = true;
        }
        if !requested.is_empty() && !accepted {
            anyhow::bail!(
                "Reasoning effort '{}' is not supported by the current model/profile (available: {})",
                effort,
                self.available_efforts().join(", ")
            );
        }
        let normalized = self.normalize_reasoning_effort_for_self(&requested);
        let mut current = self.reasoning_effort.try_write().map_err(|_| {
            anyhow::anyhow!("Cannot change reasoning effort while a request is in progress")
        })?;
        *current = normalized;
        Ok(())
    }

    fn available_efforts(&self) -> Vec<&'static str> {
        // `reasoning = false` force-disables effort switching even when a map
        // is present: the runtime rejects every rung, so advertising a ladder
        // would offer choices that always fail (greptile F11).
        if self.model_reasoning_override_for_key(&self.model_key_snapshot()) == Some(false) {
            return vec![];
        }
        // A configured per-model reasoning map defines the ladder exactly:
        // only enabled rungs are selectable (opencode per-level mapping). The
        // swarm sentinels stay appended since they are Jcode UI modes resolved
        // to the root effort before any map lookup.
        if let Some(map) = self.model_reasoning_map() {
            let mut efforts: Vec<&'static str> = jcode_base::config::REASONING_EFFORT_MAP_KEYS
                .iter()
                .copied()
                .filter(|rung| map.rung(rung).is_some_and(|config| !config.disabled))
                .collect();
            efforts.extend(jcode_provider_core::reasoning::SWARM_EFFORTS);
            return efforts;
        }
        // No-map ladders come from the shared constants, which predate the
        // `swarm-deep` sentinel. The client ladder (`configured_reasoning_
        // efforts_in`) appends both sentinels, so the runtime must accept
        // them too; otherwise selecting the advertised rung bails with
        // "not supported" (same append pattern as the map branch above).
        if self.supports_deepseek_reasoning_effort() {
            append_swarm_sentinels(jcode_provider_core::DEEPSEEK_SELECTABLE_EFFORTS.to_vec())
        } else if self.supports_openai_reasoning_effort() {
            append_swarm_sentinels(jcode_provider_core::OPENAI_SELECTABLE_EFFORTS.to_vec())
        } else if Self::profile_supports_unified_reasoning(
            self.profile_id.as_deref(),
            self.send_openrouter_headers,
        ) {
            append_swarm_sentinels(jcode_provider_core::OPENROUTER_SELECTABLE_EFFORTS.to_vec())
        } else {
            vec![]
        }
    }

    fn available_models(&self) -> Vec<&'static str> {
        // OpenRouter models are fetched dynamically from the API.
        // Static list is empty; use available_models_display for cached list.
        vec![]
    }
    fn available_models_display(&self) -> Vec<String> {
        let finalize = |models: Vec<String>| self.filter_profile_chat_supported_models(models);
        // Replace raw model ids with their configured display name aliases so
        // the picker shows the user-friendly name (opencode `name` parity).
        let apply_display_names = |mut models: Vec<String>| {
            if self.static_model_display_names.is_empty() {
                return models;
            }
            for model in &mut models {
                if let Some(display) = self
                    .static_model_display_names
                    .get(&model.to_ascii_lowercase())
                {
                    *model = display.clone();
                }
            }
            models
        };
        let with_current_model = |mut models: Vec<String>| {
            let current = self.model();
            if !current.trim().is_empty() && !models.iter().any(|model| model == &current) {
                models.insert(0, current);
            }
            models
        };

        let should_merge_static_models = self.should_merge_static_models_with_live_catalog();
        let merge_static_models = |mut models: Vec<String>| {
            if !should_merge_static_models {
                return with_current_model(models);
            }
            for model in &self.static_models {
                if !model.trim().is_empty() && !models.iter().any(|existing| existing == model) {
                    models.push(model.clone());
                }
            }
            with_current_model(models)
        };

        if !self.supports_model_catalog {
            if !self.static_models.is_empty() {
                return finalize(apply_display_names(with_current_model(
                    self.static_models.clone(),
                )));
            }
            let model = self.model();
            return finalize(apply_display_names(if model.trim().is_empty() {
                Vec::new()
            } else {
                vec![model]
            }));
        }

        if let Ok(cache) = self.models_cache.try_read()
            && cache.fetched
            && !cache.models.is_empty()
        {
            if let Some(cache_age) = cache
                .cached_at
                .and_then(|cached_at| current_unix_secs().map(|now| now.saturating_sub(cached_at)))
            {
                self.maybe_schedule_model_catalog_refresh(cache_age, "display memory cache");
            }
            return finalize(apply_display_names(merge_static_models(
                cache.models.iter().map(|m| m.id.clone()).collect(),
            )));
        }

        if let Some(cache_entry) = self.load_usable_model_disk_cache_entry() {
            let cache_age = current_unix_secs()
                .map(|now| now.saturating_sub(cache_entry.cached_at))
                .unwrap_or(0);
            if let Ok(mut cache) = self.models_cache.try_write() {
                cache.models = cache_entry.models.clone();
                cache.fetched = true;
                cache.cached_at = Some(cache_entry.cached_at);
            }
            self.maybe_schedule_model_catalog_refresh(cache_age, "display disk cache");
            return finalize(apply_display_names(merge_static_models(
                cache_entry.models.into_iter().map(|m| m.id).collect(),
            )));
        }

        // No memory or disk catalog yet. This commonly happens immediately after
        // adding a new OpenAI-compatible endpoint from `/login`: the provider is
        // hot-initialized, but the picker may render before the post-auth
        // prefetch has completed. Make the picker path self-healing by starting
        // the first `/models` fetch here, then return the best immediate
        // fallback. The background refresh publishes ModelsUpdated, which
        // invalidates/reopens the picker with the newly discovered models.
        self.maybe_schedule_model_catalog_refresh(u64::MAX, "display cache miss");

        if !self.static_models.is_empty() {
            return finalize(apply_display_names(with_current_model(
                self.static_models.clone(),
            )));
        }

        let model = self.model();
        finalize(apply_display_names(if model.trim().is_empty() {
            Vec::new()
        } else {
            vec![model]
        }))
    }

    fn available_models_for_switching(&self) -> Vec<String> {
        // The cycle handler compares entries against the raw current model
        // id, so this list must stay raw: applying display-name aliases here
        // would make every comparison miss and reset the cycle to index 0,
        // reporting successful switches while staying on the same model.
        let finalize = |models: Vec<String>| self.filter_profile_chat_supported_models(models);
        let with_current_model = |mut models: Vec<String>| {
            let current = self.model();
            if !current.trim().is_empty() && !models.iter().any(|model| model == &current) {
                models.insert(0, current);
            }
            models
        };
        // Same merge rule as `available_models_display`: configured static
        // models stay switchable next to the live/disk catalog.
        let should_merge_static_models = self.should_merge_static_models_with_live_catalog();
        let merge_static_models = |mut models: Vec<String>| {
            if !should_merge_static_models {
                return with_current_model(models);
            }
            for model in &self.static_models {
                if !model.trim().is_empty() && !models.iter().any(|existing| existing == model) {
                    models.push(model.clone());
                }
            }
            with_current_model(models)
        };
        if !self.supports_model_catalog {
            if !self.static_models.is_empty() {
                return finalize(with_current_model(self.static_models.clone()));
            }
            let model = self.model();
            return finalize(if model.trim().is_empty() {
                Vec::new()
            } else {
                vec![model]
            });
        }

        if let Ok(cache) = self.models_cache.try_read()
            && cache.fetched
            && !cache.models.is_empty()
        {
            let ids: Vec<String> = cache.models.iter().map(|m| m.id.clone()).collect();
            return finalize(merge_static_models(ids));
        }

        // No live memory catalog. Mirror `available_models_display`: fall
        // back to the saved on-disk catalog first (a named provider /models
        // fetch may have populated it), so configured models do not disappear
        // from the switching list after a restart.
        if let Some(cache_entry) = self.load_usable_model_disk_cache_entry() {
            return finalize(merge_static_models(
                cache_entry.models.into_iter().map(|m| m.id).collect(),
            ));
        }

        if !self.static_models.is_empty() {
            return finalize(with_current_model(self.static_models.clone()));
        }
        let model = self.model();
        finalize(if model.trim().is_empty() {
            Vec::new()
        } else {
            vec![model]
        })
    }

    fn model_routes(&self) -> Vec<jcode_provider_core::ModelRoute> {
        let (provider_label, api_method, detail) = self
            .direct_openai_compatible_route_parts()
            .unwrap_or_else(|| {
                (
                    "OpenRouter".to_string(),
                    "openrouter".to_string(),
                    String::new(),
                )
            });
        let live_model_ids = self.cached_live_model_ids_for_display();
        let static_model_ids: HashSet<String> = self.static_models.iter().cloned().collect();
        let is_direct_profile = self.profile_id.is_some();

        self.available_models_display()
            .into_iter()
            .filter(|model| jcode_base::provider::is_listable_model_name(model))
            .map(|model| {
                let fallback_not_live = is_direct_profile
                    && live_model_ids
                        .as_ref()
                        .map(|live| !live.contains(&model))
                        .unwrap_or_else(|| static_model_ids.contains(&model));
                let route_detail = if fallback_not_live {
                    if detail.trim().is_empty() {
                        "fallback: static provider model list".to_string()
                    } else {
                        format!("{}; fallback: static provider model list", detail)
                    }
                } else {
                    detail.clone()
                };
                let raw_model_id = self.resolve_display_name_to_id(&model);
                let raw_model_key = Self::normalized_model_key(&raw_model_id);
                let route_detail = if raw_model_id != model {
                    // Runtime routes carry raw IDs; keep the display name only
                    // as a detail marker so the picker can still show it.
                    if route_detail.trim().is_empty() {
                        format!("display: {model}")
                    } else {
                        format!("{route_detail}; display: {model}")
                    }
                } else {
                    route_detail
                };
                let route_detail =
                    if let Some(max_tokens) = self.max_output_tokens_for_key(&raw_model_key) {
                        if route_detail.trim().is_empty() {
                            format!("max output {}", max_tokens)
                        } else {
                            format!("{}; max output {}", route_detail, max_tokens)
                        }
                    } else {
                        route_detail
                    };
                jcode_provider_core::ModelRoute {
                    model: raw_model_id,
                    provider: provider_label.clone(),
                    api_method: api_method.clone(),
                    available: true,
                    detail: route_detail,
                    usage: None,
                    cheapness: None,
                }
            })
            .collect()
    }

    async fn prefetch_models(&self) -> Result<()> {
        if !self.supports_model_catalog {
            return Ok(());
        }

        let models = self.fetch_models().await?;
        self.promote_placeholder_default_model(&models);
        if self.supports_provider_features {
            // Also prefetch endpoints for the current model so preferred_provider() works immediately.
            let model = self.model();
            if load_endpoints_disk_cache(&model).is_none() {
                let _ = self.fetch_endpoints(&model).await;
            }
        }
        Ok(())
    }

    async fn refresh_model_catalog(&self) -> Result<ModelCatalogRefreshSummary> {
        let before_models = self.available_models_display();
        let before_routes = self.model_routes();

        let refreshed_models = self.refresh_models().await?;
        self.promote_placeholder_default_model(&refreshed_models);

        if self.supports_provider_features {
            let mut targets = Vec::new();
            let mut seen = HashSet::new();
            let push_target =
                |targets: &mut Vec<String>, seen: &mut HashSet<String>, model: String| {
                    if !model.trim().is_empty() && seen.insert(model.clone()) {
                        targets.push(model);
                    }
                };

            push_target(&mut targets, &mut seen, self.model());

            for model in refreshed_models.iter().map(|info| info.id.clone()).take(16) {
                push_target(&mut targets, &mut seen, model);
            }

            for model in refreshed_models.iter().map(|info| info.id.clone()) {
                if load_endpoints_disk_cache_public(&model).is_some() {
                    push_target(&mut targets, &mut seen, model);
                }
                if targets.len() >= 24 {
                    break;
                }
            }

            futures::stream::iter(targets)
                .for_each_concurrent(4, |model| async move {
                    let _ = self.refresh_endpoints(&model).await;
                })
                .await;
        }

        let after_models = self.available_models_display();
        let after_routes = self.model_routes();
        Ok(summarize_model_catalog_refresh(
            before_models,
            after_models,
            before_routes,
            after_routes,
        ))
    }

    fn supports_compaction(&self) -> bool {
        true
    }

    fn preferred_provider(&self) -> Option<String> {
        self.preferred_provider()
    }

    fn context_window(&self) -> usize {
        // Defensive: the runtime model may transiently carry a session-routing
        // `<profile>:<model>` prefix (e.g. right after session restore, before
        // set_model normalizes it). Strip it so the per-model context_window
        // lookups below hit on the bare model id instead of falling through to
        // the (large) provider default and over-budgeting the request. See #403.
        let raw_model = self.model();
        let model_id = self.strip_session_profile_prefix(&raw_model).to_string();
        // A pinned variant suffix is routing syntax, not part of the catalog id.
        // OpenRouter's `/models` lists `stealth/space-bunny-alpha` while the pinned
        // runtime model is `stealth/space-bunny-alpha@Stealth`, so comparing only the
        // pinned form matched nothing and fell through to the 200K default even
        // though the catalog entry carries context_length 1000000. Try the base id too.
        let base_model_id = model_id
            .split_once('@')
            .map(|(b, _)| b)
            .filter(|b| !b.is_empty());
        // Try cached model data from OpenRouter API
        let cache = self.models_cache.try_read();
        if let Ok(cache) = cache
            && let Some(model) = std::iter::once(model_id.as_str())
                .chain(base_model_id)
                .find_map(|id| cache.models.iter().find(|m| m.id == id))
            && let Some(ctx) = model.context_length
        {
            return ctx as usize;
        }
        // A background/profile catalog refresh may have already persisted live
        // /models metadata before this provider instance has hydrated its
        // in-memory cache. Use that live catalog context length before falling
        // back to static defaults.
        if let Some(cache_entry) = self.load_usable_model_disk_cache_entry()
            && let Some(model) = std::iter::once(model_id.as_str())
                .chain(base_model_id)
                .find_map(|id| cache_entry.models.iter().find(|m| m.id == id))
            && let Some(ctx) = model.context_length
        {
            return ctx as usize;
        }
        let normalized_model_id = model_id.trim().to_ascii_lowercase();
        if let Some(limit) = self.static_context_limits.get(&normalized_model_id) {
            return *limit;
        }
        // Config loading seeds explicit per-model context windows here. They
        // must outrank built-in profile family guesses. See #1087.
        if let Some(limit) =
            jcode_base::provider::cached_context_limit_for_model(&normalized_model_id)
        {
            return limit;
        }
        // Ollama caps the served window server-side (OLLAMA_CONTEXT_LENGTH,
        // default 4096) and silently truncates anything longer, so a model's
        // advertised trained window is not a safe budget. Until the native-API
        // probe populates the catalog above, assume the conservative server
        // default rather than over-budgeting and losing conversation history.
        //
        // This must outrank the static open-weight family table below: that
        // table is what reported 262K for `qwen3:*` on Ollama while the server
        // was actually serving 4K. It stays *below* the live catalog and the
        // user's explicit per-model `context_window`, both of which are real
        // evidence about this endpoint.
        if super::ollama_context::is_ollama_api_base(&self.api_base, self.profile_id.as_deref())
            && !super::ollama_context::is_cloud_model(&model_id)
        {
            return super::ollama_context::OLLAMA_DEFAULT_SERVING_CONTEXT as usize;
        }
        if let Some(profile_id) = self.profile_id.as_deref()
            && let Some(limit) =
                jcode_base::provider_catalog::openai_compatible_profile_context_limit(
                    profile_id, &model_id,
                )
        {
            return limit;
        }
        jcode_provider_core::context_limit_for_model_with_provider(&model_id, Some(self.name()))
            .unwrap_or(jcode_provider_core::DEFAULT_CONTEXT_LIMIT)
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            client: self.client.clone(),
            model: Arc::new(RwLock::new(
                self.model.try_read().map(|m| m.clone()).unwrap_or_default(),
            )),
            reasoning_effort: Arc::new(RwLock::new(self.reasoning_effort())),
            api_base: self.api_base.clone(),
            auth: self.auth.clone(),
            supports_provider_features: self.supports_provider_features,
            supports_model_catalog: self.supports_model_catalog,
            profile_id: self.profile_id.clone(),
            builtin_azure: self.builtin_azure,
            reasoning_effort_support: self.reasoning_effort_support,
            disable_reasoning_heuristics: self.disable_reasoning_heuristics,
            static_reasoning_config: self.static_reasoning_config.clone(),
            max_tokens: self.max_tokens,
            extra_body: self.extra_body.clone(),
            static_models: self.static_models.clone(),
            static_context_limits: self.static_context_limits.clone(),
            static_image_input_support: self.static_image_input_support.clone(),
            static_model_display_names: self.static_model_display_names.clone(),
            static_display_name_to_id: self.static_display_name_to_id.clone(),
            static_model_reasoning: self.static_model_reasoning.clone(),
            static_model_reasoning_maps: self.static_model_reasoning_maps.clone(),
            static_model_max_output_tokens: self.static_model_max_output_tokens.clone(),
            display_name: self.display_name.clone(),
            send_openrouter_headers: self.send_openrouter_headers,
            // A fork is a new conversation (new session or subagent), so it
            // gets its own stable id.
            conversation_id: new_conversation_id(),
            models_cache: Arc::clone(&self.models_cache),
            model_catalog_refresh: Arc::clone(&self.model_catalog_refresh),
            provider_routing: Arc::new(RwLock::new(
                self.provider_routing
                    .try_read()
                    .map(|r| r.clone())
                    .unwrap_or_default(),
            )),
            provider_pin: Arc::new(Mutex::new(
                self.provider_pin
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone(),
            )),
            endpoints_cache: Arc::clone(&self.endpoints_cache),
            endpoint_refresh: Arc::clone(&self.endpoint_refresh),
            http_header_overrides: self.http_header_overrides.clone(),
            random_header_candidates: Arc::clone(&self.random_header_candidates),
            random_header_rotation: Arc::clone(&self.random_header_rotation),
        })
    }
}

impl OpenRouterProvider {
    async fn complete_azure_responses(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
    ) -> Result<EventStream> {
        use jcode_provider_openai::request::{
            build_responses_input, build_tools, downgrade_web_search_calls, insert_additional_tools,
        };

        let model = self.model.read().await.clone();
        let mut input = build_responses_input(messages);
        insert_additional_tools(&mut input, messages, tools);
        downgrade_web_search_calls(&mut input);
        let api_tools = build_tools(tools);
        let mut request = serde_json::json!({
            "model": model,
            "instructions": system,
            "input": input,
            "tools": api_tools,
            "stream": true,
            "store": false,
            "include": ["reasoning.encrypted_content"],
        });
        if !api_tools.is_empty() {
            request["tool_choice"] = serde_json::json!("auto");
        }
        if let Some(max_tokens) = self.max_tokens {
            request["max_output_tokens"] = serde_json::json!(max_tokens);
        }
        if let Some(effort) = self.reasoning_effort() {
            let effort =
                jcode_base::prompt::swarm_root_reasoning_effort(&effort).unwrap_or(effort.as_str());
            request["reasoning"] = serde_json::json!({"effort": effort});
        }
        if let Some(extra) = self.extra_body.as_ref()
            && let Some(request_obj) = request.as_object_mut()
        {
            for (key, value) in extra {
                request_obj.insert(key.clone(), value.clone());
            }
        }

        jcode_provider_core::fingerprint::log_provider_canonical_input(
            "azure-openai",
            &model,
            "openai_responses_full",
            &request,
            &input,
            request.get("instructions"),
            request.get("tools"),
            Some(api_tools.len()),
            &[],
        );
        let auth = (self.auth)()?;
        let (tx, rx) = mpsc::channel::<Result<StreamEvent>>(100);
        let client = self.client.clone();
        let api_base = self.api_base.clone();
        let conversation_id = self.conversation_id.clone();
        let provider_pin = Arc::clone(&self.provider_pin);
        let http_header_overrides = self.http_header_overrides.clone();
        let random_header_candidates = Arc::clone(&self.random_header_candidates);
        let random_header_rotation = Arc::clone(&self.random_header_rotation);
        let capability_scope_key = self.capability_scope_key();
        tokio::spawn(async move {
            if tx
                .send(Ok(StreamEvent::ConnectionType {
                    connection: "https/sse".to_string(),
                }))
                .await
                .is_err()
            {
                return;
            }
            run_stream_with_retries(
                client,
                api_base,
                auth,
                false,
                http_header_overrides,
                random_header_candidates,
                random_header_rotation,
                conversation_id,
                request,
                true,
                tx,
                provider_pin,
                model,
                false,
                capability_scope_key,
            )
            .await;
        });
        Ok(Box::pin(ReceiverStream::new(rx)))
    }

    /// Normalize an api base for the capability scope key: scheme and host
    /// are case-insensitive URL parts and get lowercased, while the path is
    /// case-sensitive (RFC 3986) and keeps its exact spelling so distinct
    /// gateway routes (`/Text/v1` vs `/text/v1`) stay separate scopes.
    fn normalized_endpoint_for_scope(api_base: &str) -> String {
        let trimmed = api_base.trim();
        let (prefix, rest) = match trimmed.find("://") {
            Some(idx) => {
                let (scheme, rest) = trimmed.split_at(idx + 3);
                (scheme, rest)
            }
            None => ("", trimmed),
        };
        // Host runs until the first path char, query, or port colon; the port
        // itself is also case-insensitive.
        let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(host_end);
        format!("{prefix}{}{tail}", authority.to_ascii_lowercase())
    }

    /// Stable capability-record scope for this runtime instance.
    ///
    /// Image-input rejections are recorded per concrete endpoint, not per
    /// provider slot: named profiles are distinguished by profile id *and*
    /// api base (a profile's `base_url` can be edited while another session
    /// still holds the old endpoint), and endpoint-only runtimes (explicit
    /// `OPENROUTER_BASE_URL`, autodetected Ollama/LM Studio) by their api base
    /// alone. Profile id and api base are both stable for the instance lifetime
    /// and both are known at construction, so record and lookup paths derive
    /// the identical key. Falls back to the bare slot key when neither is
    /// present.
    pub(crate) fn capability_scope_key(&self) -> String {
        let profile_part = self
            .profile_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let api_base = self.api_base.trim();
        if let Some(profile_id) = profile_part
            && !api_base.is_empty()
        {
            return format!(
                "{}::profile:{}::endpoint:{}",
                jcode_provider_core::selection::provider_key(
                    jcode_provider_core::selection::ActiveProvider::OpenRouter,
                ),
                profile_id.to_ascii_lowercase(),
                Self::normalized_endpoint_for_scope(api_base),
            );
        }
        if let Some(profile_id) = profile_part {
            return format!(
                "{}::profile:{}",
                jcode_provider_core::selection::provider_key(
                    jcode_provider_core::selection::ActiveProvider::OpenRouter,
                ),
                profile_id.to_ascii_lowercase(),
            );
        }
        if !api_base.is_empty() {
            return format!(
                "{}::endpoint:{}",
                jcode_provider_core::selection::provider_key(
                    jcode_provider_core::selection::ActiveProvider::OpenRouter,
                ),
                Self::normalized_endpoint_for_scope(api_base),
            );
        }
        jcode_provider_core::selection::provider_key(
            jcode_provider_core::selection::ActiveProvider::OpenRouter,
        )
        .to_string()
    }

    /// The disk-cache namespace this provider's *foreground* catalog reads and
    /// writes should use.
    ///
    /// Every `new_named_openai_compatible()` constructor sets the process-global
    /// `JCODE_OPENROUTER_CACHE_NAMESPACE` env var, so with several named
    /// profiles in one process the last one constructed wins and all profiles
    /// collide on a single `<last-profile>_models.json`. The background refresh
    /// path already passes an explicit namespace; the foreground paths did not.
    /// See issue #607.
    ///
    /// Standard/direct OpenRouter and built-in profiles keep the existing
    /// env-var-driven `cache_path()` semantics.
    pub(crate) fn foreground_cache_namespace(&self) -> Option<String> {
        (self.is_user_named_profile() || self.profile_id.as_deref() == Some("grok-build"))
            .then(|| self.profile_id.clone())
            .flatten()
    }

    /// The disk cache entry usable for this provider, i.e. its own namespace
    /// (#607) and a `source_api_base` that matches this endpoint.
    pub(crate) fn load_usable_model_disk_cache_entry(
        &self,
    ) -> Option<jcode_provider_openrouter::DiskCache> {
        self.load_disk_cache_entry_for_this_profile()
            .filter(|entry| self.model_disk_cache_source_matches(entry))
            // A catalog saved under a different effective header set (changed
            // Authorization or routing header) must not be reused; the same
            // endpoint can serve different models per header. Caches written
            // before the fingerprint existed carry `None` and stay usable.
            .filter(|entry| {
                entry
                    .source_headers_fingerprint
                    .as_deref()
                    .is_none_or(|stored| {
                        stored
                            == crate::catalog_fetch::http_header_overrides_fingerprint(
                                &self.http_header_overrides,
                                &self.random_header_candidates,
                                self.random_header_rotation
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .every(),
                            )
                    })
            })
    }

    /// Load this provider's own model disk cache, ignoring the process-global
    /// namespace env var for user-named profiles (#607).
    pub(crate) fn load_disk_cache_entry_for_this_profile(
        &self,
    ) -> Option<jcode_provider_openrouter::DiskCache> {
        match self.foreground_cache_namespace() {
            Some(namespace) => {
                jcode_provider_openrouter::load_disk_cache_entry_for_namespace(&namespace)
            }
            None => jcode_provider_openrouter::load_disk_cache_entry(),
        }
    }

    /// True when this instance was built from a user-declared
    /// `[providers.<name>]` profile in config.toml rather than a built-in
    /// OpenAI-compatible profile (Cerebras, NVIDIA NIM, ...).
    pub(crate) fn is_user_named_profile(&self) -> bool {
        let Some(id) = self.profile_id.as_deref() else {
            return false;
        };
        if self.builtin_azure {
            return false;
        }
        match jcode_base::provider_catalog::openai_compatible_profile_by_id(id) {
            // A `[providers.<name>]` block that shadows a built-in profile name
            // but points somewhere else is still a user-declared endpoint, so
            // its explicit model list must be preserved.
            Some(builtin) => normalize_api_base(builtin.api_base)
                .is_some_and(|builtin_base| builtin_base != self.api_base),
            None => true,
        }
    }

    pub(crate) fn should_merge_static_models_with_live_catalog(&self) -> bool {
        // Built-in OpenAI-compatible provider profiles use `static_models` as a
        // startup/pre-catalog fallback so `/model` is useful immediately after
        // login. Once a live `/models` catalog has been fetched, the live catalog
        // is more authoritative for access control. Keeping built-in fallback
        // entries after a successful fetch can advertise preview/stale models that
        // the provider rejects at chat time, which is especially confusing for
        // direct providers such as Cerebras.
        //
        // Preserve static models for OpenRouter itself and for custom/named
        // profiles, where the user supplied the list explicitly and there may be
        // no provider-side catalog contract. A profile id that is not in the
        // built-in OpenAI-compatible catalog comes from a user-declared
        // `[providers.<name>]` block in config.toml, so its
        // `[[providers.<name>.models]]` entries must survive background
        // `/models` catalog refreshes (issue #579).
        self.supports_provider_features || self.profile_id.is_none() || self.is_user_named_profile()
    }

    fn model_supports_video_input(&self, model: &str) -> bool {
        // `name()` is always "openrouter" and routing features can be forced
        // on for arbitrary compatible endpoints. Neither proves this is the
        // actual OpenRouter service, which owns the video_url wire contract.
        if self.api_base != DEFAULT_API_BASE
            || self.builtin_azure
            || self
                .profile_id
                .as_deref()
                .is_some_and(|id| id != "openrouter")
        {
            return false;
        }
        let model = model.trim();
        self.catalog_input_support(model, "video")
            .unwrap_or_else(|| {
                // No catalog yet: allow only Google Gemini chat models, including
                // OpenRouter's floating ~google aliases and :variant suffixes.
                model
                    .trim_start_matches('~')
                    .strip_prefix("google/")
                    .is_some_and(|id| {
                        let id = id.split_once(':').map_or(id, |(base, _)| base);
                        jcode_base::provider::gemini::model_supports_video_input(id)
                    })
            })
    }

    /// `None` when the catalog has no declared input modalities for this model.
    ///
    /// Memory decides whenever it holds an opinion about the model, so a freshly
    /// fetched catalog is never overruled by a stale copy on disk. Only when
    /// memory is silent does the persisted catalog answer, and that fallback is
    /// what makes the first request after startup behave: the in-memory cache is
    /// initialised empty while the catalog is normally already on disk from the
    /// previous run, so memory alone would keep clamping images until the first
    /// refresh completed.
    ///
    /// Input capability checks are synchronous, so the in-memory read uses
    /// `try_read` rather than awaiting the tokio lock; a busy lock defers to the
    /// disk copy instead of blocking.
    pub(crate) fn catalog_input_support(&self, model_id: &str, modality: &str) -> Option<bool> {
        if !self.supports_model_catalog {
            return None;
        }
        let declares = |model: &ModelInfo| {
            (!model.input.is_empty()).then(|| {
                model
                    .input
                    .iter()
                    .any(|input| input.eq_ignore_ascii_case(modality))
            })
        };
        if let Ok(cache) = self.models_cache.try_read()
            && let Some(model) = cache
                .models
                .iter()
                .find(|model| model.id.trim().eq_ignore_ascii_case(model_id))
        {
            return declares(model);
        }
        self.load_usable_model_disk_cache_entry().and_then(|entry| {
            entry
                .models
                .iter()
                .find(|model| model.id.trim().eq_ignore_ascii_case(model_id))
                .and_then(declares)
        })
    }
}

#[cfg(test)]
#[path = "openrouter_canonical_input_tests.rs"]
mod canonical_input_tests;

#[path = "openrouter_provider_impl_display.rs"]
mod display_routes_impl;
