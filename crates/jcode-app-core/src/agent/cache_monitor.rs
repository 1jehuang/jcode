use super::*;

impl Agent {
    /// Provider identity used for cache retention lookups. Generic OpenAI is
    /// only refined when the credential mode is explicitly pinned.
    pub(super) fn kv_cache_provider_identity(&self) -> String {
        let name = self.provider.name().to_string();
        if !name.eq_ignore_ascii_case("openai") {
            return name;
        }
        match self.provider.active_explicit_credential() {
            Some(jcode_provider_core::ResolvedCredential::ApiKey) => "openai-api".into(),
            Some(jcode_provider_core::ResolvedCredential::Oauth) => "openai-oauth".into(),
            None => name,
        }
    }

    /// OAuth account serving this request. Prompt caches are per account, so
    /// a failover between accounts must be attributed, not reported as an
    /// unexplained provider eviction.
    pub(super) fn kv_cache_account_identity(&self) -> Option<String> {
        if self.provider.active_resolved_credential()
            != Some(jcode_provider_core::ResolvedCredential::Oauth)
        {
            return None;
        }
        // An unbound runtime authenticates with the globally active account.
        self.provider.oauth_account_label().or_else(|| {
            match jcode_provider_core::parse_provider_hint(self.provider.name()) {
                Some(jcode_provider_core::ActiveProvider::Claude) => {
                    crate::auth::claude::active_account_label()
                }
                Some(jcode_provider_core::ActiveProvider::OpenAI) => {
                    crate::auth::codex::active_account_label()
                }
                _ => None,
            }
        })
    }

    pub(crate) fn note_cache_warmed(&mut self, cache_read_tokens: u64) {
        self.kv_cache_monitor.note_cache_warmed(cache_read_tokens);
    }

    pub(crate) fn note_cache_warmed_at(&mut self, warmed_at: Instant, cache_read_tokens: u64) {
        self.kv_cache_monitor
            .note_cache_warmed_at(warmed_at, cache_read_tokens);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin_request_cache_tracking(
        &mut self,
        cache_signature_messages: &[Message],
        ephemeral_signature_messages: &[Message],
        send_messages: &[Message],
        tools: &[ToolDefinition],
        split_prompt: &crate::prompt::SplitSystemPrompt,
        model_at_request_start: &str,
        event_tx: &crate::stream_batching::BatchingSender,
    ) -> Option<(Vec<Message>, Vec<ToolDefinition>, String, String)> {
        // Providers place the dynamic block ahead of the transcript (in
        // the system param or right after the latest user prompt), so a
        // change there is a harness-caused miss and must be attributed.
        let system_signature_text = if split_prompt.dynamic_part.is_empty() {
            std::borrow::Cow::Borrowed(split_prompt.static_part.as_str())
        } else {
            std::borrow::Cow::Owned(format!(
                "{}\n\n{}",
                split_prompt.static_part, split_prompt.dynamic_part
            ))
        };
        let kv_request = kv_cache_request_event(
            cache_signature_messages,
            tools,
            &system_signature_text,
            ephemeral_signature_messages,
        );
        drop(system_signature_text);
        self.begin_kv_cache_monitor_request(&kv_request, model_at_request_start);
        let warm_capture = self.capture_cache_warm_inputs(
            send_messages,
            tools,
            &split_prompt.static_part,
            &split_prompt.dynamic_part,
        );
        if let Err(error) = event_tx.send(kv_request) {
            logging::debug(&format!("KV request event receiver disconnected: {error}"));
        }
        warm_capture
    }

    pub(super) fn capture_cache_warm_inputs(
        &self,
        send_messages: &[Message],
        tools: &[ToolDefinition],
        system_static: &str,
        system_dynamic: &str,
    ) -> Option<(Vec<Message>, Vec<ToolDefinition>, String, String)> {
        crate::cache_warmer::pause_for_foreground_request(&self.session.id);
        let name = self.provider.name();
        (name.eq_ignore_ascii_case("claude") || name.eq_ignore_ascii_case("anthropic")).then(|| {
            (
                send_messages.to_vec(),
                tools.to_vec(),
                system_static.to_string(),
                system_dynamic.to_string(),
            )
        })
    }

    pub(super) fn record_cache_warm_completion(
        &self,
        warm_capture: Option<(Vec<Message>, Vec<ToolDefinition>, String, String)>,
        usage_input: Option<u64>,
        usage_cache_read: Option<u64>,
        usage_cache_creation: Option<u64>,
    ) {
        let Some((warm_messages, warm_tools, warm_static, warm_dynamic)) = warm_capture else {
            return;
        };
        let reusable_tokens = crate::compaction::reusable_cache_tokens_from_usage(
            self.provider.name(),
            usage_input.unwrap_or(0),
            usage_cache_read,
            usage_cache_creation,
        );
        let served_model = self.provider.model();
        let ttl_secs = crate::provider::cache_ttl_for_provider_model(
            self.provider.name(),
            Some(&served_model),
        )
        .unwrap_or(if crate::provider::anthropic::is_cache_ttl_1h() {
            3600
        } else {
            300
        });
        crate::cache_warmer::record_request_completed(crate::cache_warmer::WarmSnapshot {
            session_id: self.session.id.clone(),
            provider: Arc::clone(&self.provider),
            provider_name: self.provider.name().to_string(),
            model: served_model,
            service_tier: self.provider.service_tier(),
            account_label: self.provider.serving_oauth_account_label(),
            is_child_worker: self.inline_output_tap || self.session.parent_id.is_some(),
            messages: warm_messages,
            tools: warm_tools,
            system_static: warm_static,
            system_dynamic: warm_dynamic,
            ttl: std::time::Duration::from_secs(ttl_secs),
            cached_tokens: reusable_tokens,
            last_activity_at: Instant::now(),
            phase: crate::cache_warmer::WarmPhase::Streaming,
        });
    }

    pub(super) fn begin_kv_cache_monitor_request(&mut self, event: &ServerEvent, model: &str) {
        // Apply any cache warm that completed while the agent mutex was held
        // (e.g. during a long tool wait) before evaluating TTL expiry.
        if let Some((warmed_at, cache_read_tokens)) =
            crate::cache_warmer::take_pending_warm_refresh(&self.session.id)
        {
            self.kv_cache_monitor
                .note_cache_warmed_at(warmed_at, cache_read_tokens);
        }
        let ServerEvent::KvCacheRequest {
            system_static_hash,
            tools_hash,
            messages_hash,
            message_hashes,
            message_count,
            tool_count,
            ..
        } = event
        else {
            return;
        };
        let provider = self.kv_cache_provider_identity();
        let route = crate::kv_cache_monitor::RequestRoute {
            cache_ttl_secs: crate::provider::cache_ttl_for_provider_model(&provider, Some(model)),
            ttl_is_estimate: crate::provider::cache_ttl_is_estimate(&provider),
            provider,
            model: model.to_string(),
            upstream_provider: self.last_upstream_provider.clone(),
            account: self.kv_cache_account_identity(),
        };
        let signature = crate::kv_cache_monitor::RequestSignature {
            system_static_hash: *system_static_hash,
            tools_hash: *tools_hash,
            tool_count: *tool_count,
            messages_hash: *messages_hash,
            message_hashes: message_hashes.clone(),
            message_count: *message_count,
        };
        self.kv_cache_monitor.begin_request(route, signature);
    }

    /// Classify the completed request's usage. Returns the event to send when
    /// the request missed the KV cache.
    pub(super) fn finish_kv_cache_monitor_request(
        &mut self,
        input: u64,
        cache_read: Option<u64>,
        cache_creation: Option<u64>,
    ) -> Option<ServerEvent> {
        let reusable = crate::compaction::reusable_cache_tokens_from_usage(
            self.provider.name(),
            input,
            cache_read,
            cache_creation,
        );
        let miss = self.kv_cache_monitor.finish_request(reusable, cache_read)?;
        let expected_refresh = matches!(
            miss.reason,
            crate::kv_cache_monitor::MissReason::Compaction
                | crate::kv_cache_monitor::MissReason::DailyRollover
        );
        let label = if expected_refresh {
            "KV_CACHE_REFRESH"
        } else {
            "KV_CACHE_MISS"
        };
        let diagnostic = format!(
            "{label} session={} reason={} harness_caused={} missed={} expected={} read={} documented={:?} detail={:?}",
            self.session.id,
            miss.reason.id(),
            miss.reason.harness_caused(),
            miss.missed_tokens,
            miss.expected_tokens,
            miss.read_tokens,
            miss.documented_cause,
            miss.detail,
        );
        if expected_refresh {
            logging::info(&diagnostic);
        } else {
            logging::warn(&diagnostic);
        }
        Some(ServerEvent::KvCacheMiss {
            reason: miss.reason.id().to_string(),
            harness_caused: miss.reason.harness_caused(),
            missed_tokens: miss.missed_tokens,
            expected_tokens: miss.expected_tokens,
            read_tokens: miss.read_tokens,
            message: miss.message(),
            documented_cause: miss.documented_cause,
        })
    }
}
