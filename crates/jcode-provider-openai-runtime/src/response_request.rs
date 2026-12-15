use super::*;

/// Historical canonical selection, sorted exactly like serde_json's object map.
pub(super) fn canonical_request_fields(request: &Value) -> [(&'static str, &Value); 12] {
    [
        "context_management",
        "include",
        "input",
        "instructions",
        "model",
        "parallel_tool_calls",
        "prompt_cache_key",
        "prompt_cache_retention",
        "reasoning",
        "service_tier",
        "tool_choice",
        "tools",
    ]
    .map(|key| (key, request.get(key).unwrap_or(&Value::Null)))
}

impl OpenAIProvider {
    // Only Persistent can use a client budget. Codex sends disabled and a
    // compacted API switch sends max. Explicit Max must not get a deadline.
    pub(super) fn apply_client_budget(
        request: &mut Value,
        messages: &[ChatMessage],
        requested: Option<&str>,
    ) {
        if requested != Some("persistent")
            || messages.is_empty()
            || !matches!(
                request["reasoning"]["effort"].as_str(),
                Some("disabled" | "max")
            )
        {
            return;
        }
        // A tool result is a user-role message, not a new turn.
        let start = messages
            .iter()
            .rev()
            .find(|m| {
                m.role == jcode_message_types::Role::User
                    && !m
                        .content
                        .iter()
                        .any(|b| matches!(b, jcode_message_types::ContentBlock::ToolResult { .. }))
            })
            .and_then(|m| m.timestamp)
            .unwrap_or_else(chrono::Utc::now);
        let deadline = start + chrono::Duration::hours(24);
        let Some(input) = request.get_mut("input").and_then(Value::as_array_mut) else {
            return;
        };
        let pos = input
            .iter()
            .rposition(|item| item["role"] == "user")
            .unwrap_or(0);
        input.insert(pos, serde_json::json!({"role":"developer", "content":format!(
            "<persistent_mode>\nKeep working on the requested task until complete. Verify the result and follow through on useful in-scope next steps. Respect user boundaries. The task deadline is {}. Use the clock if available to check time. Finish promptly once done, without waiting out the budget.\n</persistent_mode>", deadline.to_rfc3339()
        )}));
    }

    /// Shared request settings keep speculative warmup and foreground generation
    /// identical even when reasoning, tools, cache policy, or service tier change.
    pub(super) async fn response_request(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: &str,
    ) -> Value {
        let model_id = self.model_id().await;
        let is_chatgpt_mode = Self::is_chatgpt_mode(&*self.credentials.read().await);
        self.response_request_for_model(&model_id, messages, tools, system, is_chatgpt_mode)
    }

    pub(super) fn response_request_for_model(
        &self,
        model_id: &str,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: &str,
        is_chatgpt_mode: bool,
    ) -> Value {
        let hosted_tools =
            native_web_search::hosted_tools_for_request(model_id, is_chatgpt_mode, tools);
        let reasoning_effort = self.effective_effort_for_model(model_id);
        // Map the `swarm` sentinel (and any future aliases) to the real effort
        // value the API understands.
        let api_reasoning_effort = self.api_reasoning_effort(reasoning_effort.as_deref());
        let input = Self::response_input(
            messages,
            tools,
            hosted_tools.is_empty(),
            !is_chatgpt_mode
                && persistent_reasoning::supported(model_id, api_reasoning_effort.as_deref()),
        );
        let tools = native_web_search::without_local_websearch(tools, &hosted_tools);
        let mut api_tools = build_tools(&tools);
        api_tools.extend(hosted_tools);
        let service_tier = self.effective_service_tier(model_id);
        let native_compaction_threshold =
            self.native_compaction_threshold_for_context_window(self.context_window());
        let mut request = Self::build_response_request(
            model_id,
            system.to_string(),
            input,
            &api_tools,
            is_chatgpt_mode,
            self.max_output_tokens,
            api_reasoning_effort.as_deref(),
            service_tier.as_deref(),
            Some(&self.cache_routing_key()),
            self.prompt_cache_retention.as_deref(),
            native_compaction_threshold,
        );
        Self::apply_client_budget(&mut request, messages, api_reasoning_effort.as_deref());
        request
    }

    pub(super) fn response_input(
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        downgrade_search: bool,
        persistent: bool,
    ) -> Vec<Value> {
        let mut input = jcode_base::provider::openai_request::build_responses_input_for_route(
            messages, persistent, true,
        );
        insert_additional_tools(&mut input, messages, tools);
        if downgrade_search {
            native_web_search::downgrade_web_search_calls(&mut input);
        }
        input
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "request construction threads explicit per-request OpenAI settings without hidden state"
    )]
    pub(super) fn build_response_request<'a>(
        model_id: &str,
        instructions: String,
        input: impl Into<std::borrow::Cow<'a, [Value]>>,
        api_tools: &[Value],
        is_chatgpt_mode: bool,
        max_output_tokens: Option<u32>,
        reasoning_effort: Option<&str>,
        service_tier: Option<&str>,
        prompt_cache_key: Option<&str>,
        prompt_cache_retention: Option<&str>,
        native_compaction_threshold: Option<usize>,
    ) -> Value {
        let mut tools = api_tools.to_vec();
        let persistent = persistent_reasoning::supported(model_id, reasoning_effort);
        // The hosted `image_generation` tool is only available to general
        // ChatGPT/GPT models on the Responses backend. Codex models
        // (`*-codex*`) reject unknown hosted tools, so don't attach it for them.
        if is_chatgpt_mode && model_supports_image_generation(model_id) {
            tools.push(serde_json::json!({ "type": "image_generation" }));
        }

        let mut input = input.into();
        // On these models top-level instructions trail the cacheable history.
        // Keep stable guidance in history, including on previous_response_id
        // continuations. Retain the string field for the ChatGPT endpoint.
        let instructions = if !instructions.is_empty()
            && ["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.3-astra"]
                .iter()
                .any(|family| {
                    model_id == *family
                        || model_id
                            .strip_prefix(family)
                            .is_some_and(|s| s.starts_with('-'))
                }) {
            input.to_mut().insert(
                0,
                serde_json::json!({"role": "developer", "content": instructions}),
            );
            String::new()
        } else {
            instructions
        };
        // Persistent is a Jcode mode, never a wire effort, even during model switches.
        let reasoning = if persistent && is_chatgpt_mode {
            // Codex ModelInfo::resolve_reasoning_effort maps Persistent to
            // "disabled". The ChatGPT gateway rejects a hosted clock.
            Some(openai_stream_runtime::reasoning_payload("disabled"))
        } else if persistent {
            persistent_reasoning::configure(input.to_mut(), &mut tools)
        } else {
            reasoning_effort
                .filter(|e| *e != "persistent")
                .map(openai_stream_runtime::reasoning_payload)
        };
        // Move the input and tool arrays directly into the envelope. json!
        // would serialize owned Values and clone the entire history.
        let mut request = Value::Object(
            [
                ("model", Value::from(model_id)),
                ("instructions", Value::String(instructions)),
                ("input", Value::Array(input.into_owned())),
                ("tools", Value::Array(tools)),
                ("tool_choice", Value::from("auto")),
                ("parallel_tool_calls", Value::Bool(false)),
                ("stream", Value::Bool(true)),
                ("store", Value::Bool(false)),
                (
                    "include",
                    serde_json::json!(["reasoning.encrypted_content"]),
                ),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
        );

        if !is_chatgpt_mode && let Some(max_output_tokens) = max_output_tokens {
            request["max_output_tokens"] = serde_json::json!(max_output_tokens);
        }

        if let Some(reasoning) = reasoning {
            request["reasoning"] = reasoning;
        }

        // The provider filters against the actual request model before building.
        if let Some(service_tier) = service_tier {
            request["service_tier"] = serde_json::json!(service_tier);
        }

        if let Some(compact_threshold) = native_compaction_threshold {
            request["context_management"] = serde_json::json!([
                {
                    "type": "compaction",
                    "compact_threshold": compact_threshold,
                }
            ]);
        }

        // Codex sends this for OAuth too. ChatGPT additionally derives cache
        // affinity from the matching session-id transport header.
        if let Some(key) = prompt_cache_key {
            request["prompt_cache_key"] = serde_json::json!(key);
        }
        if !is_chatgpt_mode
            && let Some(retention) =
                Self::effective_prompt_cache_retention(model_id, prompt_cache_retention)
        {
            request["prompt_cache_retention"] = serde_json::json!(retention);
        }

        request
    }
}
