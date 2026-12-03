use super::*;

#[derive(Clone)]
struct DefaultFollowingSource {
    inner: Arc<dyn Provider>,
    serving: Option<String>,
    selections: Arc<std::sync::atomic::AtomicUsize>,
}
#[async_trait::async_trait]
impl Provider for DefaultFollowingSource {
    async fn complete(
        &self,
        _: &[Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        panic!("countdown controls must not invoke inference")
    }
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn model(&self) -> String {
        self.inner.model()
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        self.inner.active_resolved_credential()
    }
    fn oauth_account_scope(&self) -> jcode_provider_core::AccountScope {
        jcode_provider_core::AccountScope::Default
    }
    fn serving_oauth_account_label(&self) -> Option<String> {
        self.serving.clone()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    fn set_model(&self, model: &str) -> Result<()> {
        self.inner.set_model(model)?;
        self.selections
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Ok(())
    }
}

#[test]
fn default_following_local_countdown_uses_serving_account_consent() {
    for (known, enrolled) in [(true, true), (true, false), (false, true)] {
        with_temp_jcode_home(|| {
            write_test_config(
                "[provider]\ncross_provider_failover = \"countdown\"\nexhausted_usage_immediate_failover = false\n",
            );
            let (mut app, _) = create_switchable_test_app("openai");
            let selections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            app.provider = Arc::new(DefaultFollowingSource {
                inner: app.provider.clone(),
                serving: known.then(|| "openai-otter".into()),
                selections: selections.clone(),
            });
            let mut pool = crate::auth::account_pool::AccountPool::load();
            pool.members = vec!["openai:openai-fox".into()];
            pool.excluded.clear();
            if enrolled {
                pool.members.push("openai:openai-otter".into());
            } else {
                pool.excluded.push("openai:openai-otter".into());
            }
            pool.save().unwrap();
            let prompt = crate::provider::ProviderFailoverPrompt {
                from_provider: "openai".into(),
                from_label: "Current window".into(),
                to_provider: "openai".into(),
                to_label: "OpenAI fox".into(),
                target_route: Some("openai-oauth@openai-fox:gpt-5.4".into()),
                reason: "OAuth usage exhausted".into(),
                estimated_input_chars: 400,
                estimated_input_tokens: 100,
            };
            app.handle_turn_error(failover_error_message(&prompt));
            assert!(app.pending_provider_failover.is_some());
            app.pending_provider_failover.as_mut().unwrap().deadline =
                Instant::now() - Duration::from_secs(1);
            app.maybe_progress_provider_failover_countdown();
            assert_eq!(
                selections.load(std::sync::atomic::Ordering::Acquire),
                usize::from(known && enrolled),
                "known={known}, enrolled={enrolled}"
            );
            assert!(app.pending_provider_failover.is_none());
            if !known || !enrolled {
                assert!(!app.pending_turn);
            }
        });
    }
}

#[test]
fn later_same_model_manual_choice_cancels_old_countdown_but_rejection_preserves_it() {
    for accepted in [false, true] {
        with_temp_jcode_home(|| {
            write_test_config(
                "[provider]\ncross_provider_failover = \"countdown\"\nexhausted_usage_immediate_failover = false\n",
            );
            let (mut app, _) = create_switchable_test_app("openai");
            let prompt = crate::provider::ProviderFailoverPrompt {
                from_provider: "openai".into(),
                from_label: "Current window".into(),
                to_provider: "openai".into(),
                to_label: "OpenAI fox".into(),
                target_route: Some("openai-oauth@openai-fox:gpt-5.4".into()),
                reason: "OAuth usage exhausted".into(),
                estimated_input_chars: 400,
                estimated_input_tokens: 100,
            };
            app.handle_turn_error(failover_error_message(&prompt));
            assert!(app.pending_provider_failover.is_some());
            let command = if accepted {
                "/model openai-oauth@openai-fox:gpt-5.4"
            } else {
                "/model rejected-choice"
            };
            assert!(crate::tui::app::model_context::handle_model_command(
                &mut app, command
            ));
            assert_eq!(app.pending_provider_failover.is_none(), accepted);
            if accepted {
                assert!(!app.maybe_progress_provider_failover_countdown());
            }
        });
    }
}
