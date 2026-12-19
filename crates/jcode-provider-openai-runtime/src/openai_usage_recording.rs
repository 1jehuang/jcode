//! Observe terminal usage at the transport, never at the TUI consumer.
use super::*;
use jcode_base::provider_activity::{ResponseUsage, UsageDestination};

pub(crate) struct UsageRecorder {
    destination: Option<UsageDestination>,
    model: String,
    tier: Option<String>,
}

impl UsageRecorder {
    pub(crate) fn capture(creds: &CodexCredentials, request: &Value) -> Self {
        Self::new(
            creds,
            openai_request_model(request),
            request
                .get("service_tier")
                .and_then(Value::as_str)
                .map(str::to_owned),
        )
    }

    pub(crate) fn new(creds: &CodexCredentials, model: String, tier: Option<String>) -> Self {
        let destination = UsageDestination::openai(creds);
        Self {
            destination,
            model,
            tier,
        }
    }

    pub(crate) async fn observe_response(&mut self, body: &Value) {
        if let Some(model) = body["model"].as_str().filter(|s| !s.trim().is_empty()) {
            self.model = model.to_owned();
        }
        if let Some(tier) = body["service_tier"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            self.tier = Some(tier.to_owned());
        }
        if let Some(usage) = jcode_provider_openai::stream::extract_usage_from_response(body) {
            self.observe(&usage).await;
        }
    }

    pub(crate) async fn observe(&mut self, event: &StreamEvent) {
        if self.destination.is_none() {
            return;
        }
        // Both WebSocket and HTTP parsers queue actual metadata before usage.
        // A downgraded speed or a substituted model overrides the request.
        match event {
            StreamEvent::ResolvedModel { model } if !model.trim().is_empty() => {
                self.model.clone_from(model)
            }
            StreamEvent::ServiceTier { tier, .. } if !tier.trim().is_empty() && tier != "auto" => {
                self.tier = Some(tier.clone())
            }
            _ => {}
        }
        // The Responses parser emits TokenUsage only from terminal
        // response.completed / response.incomplete, not incremental deltas.
        let StreamEvent::TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        } = event
        else {
            return;
        };
        let Some(destination) = self.destination.take() else {
            return;
        };
        destination
            .record(
                &self.model,
                self.tier.as_deref(),
                ResponseUsage {
                    input: *input_tokens,
                    output: *output_tokens,
                    read: *cache_read_input_tokens,
                    write: *cache_creation_input_tokens,
                    ttls: None,
                },
            )
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds(access: &str, refresh: &str) -> CodexCredentials {
        CodexCredentials {
            access_token: access.into(),
            refresh_token: refresh.into(),
            id_token: None,
            account_id: Some("shared-id".into()),
            expires_at: None,
        }
    }
    #[tokio::test]
    async fn api_credentials_record_only_spend_and_use_served_metadata_once() {
        let _lock = jcode_base::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        let old = jcode_env::var_os("JCODE_HOME");
        jcode_base::env::set_var("JCODE_HOME", temp.path());
        let mut recorder = UsageRecorder::capture(
            &creds("api-key", ""),
            &serde_json::json!({"model":"alias","service_tier":"priority"}),
        );
        observe_frame(&mut recorder).await;
        let spend = jcode_base::provider_activity::spend_snapshot("openai:api-key").unwrap();
        assert!((spend.all_time_usd - 0.302).abs() < 1e-10);
        assert!(!temp.path().join("openai_oauth_usage.json").exists());
        match old {
            Some(old) => jcode_base::env::set_var("JCODE_HOME", old),
            None => jcode_base::env::remove_var("JCODE_HOME"),
        }
    }

    async fn observe_frame(recorder: &mut UsageRecorder) {
        let frame = r#"{"type":"response.incomplete","response":{"model":"gpt-6.3-astra-2026-12-01","service_tier":"default","usage":{"input_tokens":100000,"output_tokens":2000,"input_tokens_details":{"cached_tokens":80000,"cache_write_tokens":15000},"output_tokens_details":{"reasoning_tokens":1000}}}}"#;
        let mut pending = VecDeque::new();
        let first = parse_openai_response_event(
            frame,
            &mut false,
            &mut false,
            &mut HashMap::new(),
            &mut HashSet::new(),
            &mut pending,
        )
        .unwrap();
        for event in std::iter::once(first).chain(pending) {
            recorder.observe(&event).await;
            recorder.observe(&event).await;
        }
    }

    #[tokio::test]
    async fn terminal_usage_recorded_once_before_delivery() {
        let _lock = jcode_base::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        let old = jcode_env::var_os("JCODE_HOME");
        jcode_base::env::set_var("JCODE_HOME", temp.path());
        let mut recorder = UsageRecorder {
            destination: Some(UsageDestination::ChatGpt("captured".into())),
            model: "alias".into(),
            tier: Some("priority".into()),
        };
        observe_frame(&mut recorder).await;
        let rows = jcode_base::provider_activity::openai_oauth_usage_summary("captured");
        assert!(
            rows[1].1.contains(
                "100,000 in · 2,000 out · 80,000 cached · 15,000 cache creation · $0.30 est."
            ),
            "{rows:?}"
        );
        assert!(!temp.path().join("provider_activity.json").exists());
        if let Some(old) = old {
            jcode_base::env::set_var("JCODE_HOME", old);
        } else {
            jcode_base::env::remove_var("JCODE_HOME");
        }
    }
}
