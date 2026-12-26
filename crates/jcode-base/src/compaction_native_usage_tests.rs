use super::*;

struct UsageOnlyNativeProvider {
    accounting_attributions: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl Provider for UsageOnlyNativeProvider {
    fn context_window(&self) -> usize {
        128_000
    }

    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        unreachable!("fallback uses simple completion")
    }

    fn name(&self) -> &str {
        "mock-native"
    }

    fn model(&self) -> String {
        // generate_compaction_artifact asks for model attribution only at its
        // accounting boundaries, once for each separately billed attempt.
        self.accounting_attributions
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        "mock-model".to_string()
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            accounting_attributions: self.accounting_attributions.clone(),
        })
    }

    async fn native_compact(
        &self,
        _messages: &[Message],
        _existing_summary_text: Option<&str>,
        _existing_openai_encrypted_content: Option<&str>,
    ) -> Result<jcode_provider_core::NativeCompactionResult> {
        Ok(jcode_provider_core::NativeCompactionResult {
            summary_text: None,
            openai_encrypted_content: None,
            usage: Some(jcode_provider_core::SimpleCompletionUsage {
                input_tokens: Some(120),
                output_tokens: Some(8),
                ..Default::default()
            }),
        })
    }

    async fn complete_simple_with_usage(
        &self,
        _prompt: &str,
        _system: &str,
    ) -> Result<(String, jcode_provider_core::SimpleCompletionUsage)> {
        assert_eq!(
            self.accounting_attributions
                .load(std::sync::atomic::Ordering::SeqCst),
            1,
            "native attempt must be accounted before starting fallback"
        );
        Ok((
            "fallback summary".to_string(),
            jcode_provider_core::SimpleCompletionUsage {
                input_tokens: Some(20),
                output_tokens: Some(4),
                ..Default::default()
            },
        ))
    }
}

#[tokio::test]
async fn usage_only_native_compaction_accounts_attempt_then_falls_back() {
    let attributions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = Arc::new(UsageOnlyNativeProvider {
        accounting_attributions: attributions.clone(),
    });
    let result =
        generate_compaction_artifact(provider, vec![make_text_message(Role::User, "hello")], None)
            .await
            .unwrap();
    assert_eq!(result.summary_text, "fallback summary");
    assert!(result.openai_encrypted_content.is_none());
    assert_eq!(attributions.load(std::sync::atomic::Ordering::SeqCst), 2);
}

struct RestoreHome(Option<std::ffi::OsString>);

impl Drop for RestoreHome {
    fn drop(&mut self) {
        if let Some(home) = &self.0 {
            crate::env::set_var("JCODE_HOME", home);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
        crate::config::Config::invalidate_cache();
    }
}

/// Native compaction always fails, text summaries always work.
struct FailingNativeProvider {
    mode: Option<&'static str>,
}

#[async_trait::async_trait]
impl Provider for FailingNativeProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        unreachable!("compaction uses simple completion")
    }

    fn name(&self) -> &str {
        "failing-native"
    }

    fn native_compaction_mode(&self) -> Option<String> {
        self.mode.map(str::to_string)
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self { mode: self.mode })
    }

    async fn complete_simple_with_usage(
        &self,
        _prompt: &str,
        _system: &str,
    ) -> Result<(String, jcode_provider_core::SimpleCompletionUsage)> {
        Ok(("text summary".to_string(), Default::default()))
    }
}

#[test]
fn failed_native_compaction_keeps_encrypted_history() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();

    let messages = vec![make_text_message(Role::User, "hello"); RECENT_TURNS_TO_KEEP + 3];
    let state = crate::session::StoredCompactionState {
        summary_text: String::new(),
        openai_encrypted_content: Some("opaque-history".to_string().into()),
        covers_up_to_turn: 1,
        original_turn_count: 1,
        compacted_count: 1,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        // Only a provider that can replay the encrypted history has a mode.
        for (mode, keeps_history) in [(Some("explicit"), true), (None, false)] {
            let mut manager = CompactionManager::new().with_budget(1_000);
            manager.restore_persisted_state_with(&state, &messages);
            manager.update_observed_input_tokens(850);
            manager
                .force_compact_with(&messages, Arc::new(FailingNativeProvider { mode }))
                .unwrap();
            while manager.is_compacting() {
                tokio::task::yield_now().await;
                manager.check_and_apply_compaction_with(&messages);
            }
            let sent = manager.messages_for_api_with(&messages);
            assert_eq!(
                matches!(
                    &sent[0].content[0],
                    ContentBlock::OpenAICompaction { encrypted_content }
                        if encrypted_content == "opaque-history"
                ),
                keeps_history
            );
            assert_eq!(manager.compacted_count == 1, keeps_history);
        }
    });
}
