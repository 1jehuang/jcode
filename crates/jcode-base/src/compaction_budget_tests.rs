use super::*;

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

#[derive(Clone)]
struct SmallWindowProvider(Arc<std::sync::Mutex<Vec<String>>>, usize);

impl SmallWindowProvider {
    fn new(window: usize) -> Self {
        Self(Default::default(), window)
    }
}

#[async_trait::async_trait]
impl Provider for SmallWindowProvider {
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
        "small-window"
    }

    fn context_window(&self) -> usize {
        self.1
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    async fn complete_simple_with_usage(
        &self,
        prompt: &str,
        _system: &str,
    ) -> Result<(String, jcode_provider_core::SimpleCompletionUsage)> {
        self.0.lock().unwrap().push(prompt.to_string());
        Ok(("summary".to_string(), Default::default()))
    }
}

fn with_small_window(test: impl std::future::Future<Output = ()>) {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test);
}

async fn compact_prefix(
    messages: &mut Vec<Message>,
    provider: &SmallWindowProvider,
) -> CompactionManager {
    let prefix_len = messages.len();
    messages.extend(vec![
        make_text_message(Role::User, "recent");
        RECENT_TURNS_TO_KEEP
    ]);
    let mut manager = CompactionManager::new().with_budget(1_000);
    for _ in messages.iter() {
        manager.notify_message_added();
    }
    manager.update_observed_input_tokens(850);
    manager
        .force_compact_with(messages, Arc::new(provider.clone()))
        .unwrap();
    assert_eq!(manager.pending_cutoff, prefix_len);
    while manager.is_compacting() {
        tokio::task::yield_now().await;
        manager.check_and_apply_compaction_with(messages);
    }
    manager
}

#[test]
fn header_only_compaction_keeps_the_message() {
    with_small_window(async {
        let provider = SmallWindowProvider::new(4_140);
        let mut messages = vec![make_text_message(Role::User, "keep this")];
        let manager = compact_prefix(&mut messages, &provider).await;
        assert_eq!(manager.active_messages(&messages).len(), messages.len());
        assert!(manager.active_summary.is_none());
        assert!(provider.0.lock().unwrap().is_empty());
    });
}

#[test]
fn header_only_transfer_rejects_a_single_message() {
    with_small_window(async {
        let provider = SmallWindowProvider::new(4_140);
        let messages = vec![make_text_message(Role::User, "keep this")];
        let transfer =
            build_transfer_compaction_state(Arc::new(provider.clone()), messages, None).await;
        assert!(transfer.is_err());
        assert!(provider.0.lock().unwrap().is_empty());
    });
}

#[test]
fn oversized_leading_tool_pair_is_kept_and_transfer_fails() {
    with_small_window(async {
        let mut call = make_text_message(Role::Assistant, "");
        call.content = vec![ContentBlock::ToolUse {
            id: "call".into(),
            name: "write".into(),
            input: serde_json::json!({"text": "a".repeat(5_000)}),
            thought_signature: None,
        }]
        .into();
        let mut result = make_text_message(Role::User, "");
        result.content = vec![ContentBlock::ToolResult {
            tool_use_id: "call".into(),
            content: "written".into(),
            is_error: None,
        }]
        .into();
        let mut messages = vec![call, result];
        let provider = SmallWindowProvider::new(5_000);
        let manager = compact_prefix(&mut messages, &provider).await;
        let transfer =
            build_transfer_compaction_state(Arc::new(provider.clone()), messages, None).await;
        assert_eq!((manager.compacted_count, transfer.is_err()), (0, true));
        assert!(manager.active_summary.is_none());
        assert!(provider.0.lock().unwrap().is_empty());
    });
}

#[test]
fn messages_that_do_not_fit_the_summary_request_are_not_dropped() {
    with_small_window(async {
        let mut messages = vec![
            make_text_message(Role::User, &format!("FIRST {}", "a".repeat(1_800))),
            make_text_message(Role::User, &format!("{} LAST", "b".repeat(1_800))),
        ];
        let provider = SmallWindowProvider::new(5_000);
        let manager = compact_prefix(&mut messages, &provider).await;
        assert!(!provider.0.lock().unwrap()[0].contains("LAST"));
        assert_eq!(manager.compacted_count, 1);
        let active = manager.active_messages(&messages);
        assert_eq!(active.len(), messages.len() - 1);
        assert!(matches!(
            &active[0].content[0],
            ContentBlock::Text { text, .. } if text.ends_with("LAST")
        ));

        // A transfer hands over only the summary, so every message must reach it.
        let provider = SmallWindowProvider::new(5_000);
        let state =
            build_transfer_compaction_state(Arc::new(provider.clone()), messages.clone(), None)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(state.covers_up_to_turn, messages.len());
        let requests = provider.0.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|prompt| prompt.len() <= 4_000));
        assert!(requests[0].contains("FIRST"));
        assert!(requests[1].contains("## Previous Summary") && requests[1].contains("LAST"));
    });
}

#[test]
fn max_context_tokens_caps_budget_from_large_window_models() {
    // A 1M-window model with the default 0.80 trigger lets a session reach
    // ~800k tokens per request before anything folds. The operator cap bounds
    // that regardless of what the provider advertises.
    let cfg = crate::config::CompactionConfig {
        max_context_tokens: 200_000,
        ..Default::default()
    };
    assert_eq!(CompactionManager::capped_budget(&cfg, 1_000_000), 200_000);
    // A model smaller than the cap keeps its own window.
    assert_eq!(CompactionManager::capped_budget(&cfg, 128_000), 128_000);
}

#[test]
fn max_context_tokens_zero_means_no_cap() {
    let cfg = crate::config::CompactionConfig::default();
    assert_eq!(CompactionManager::capped_budget(&cfg, 1_000_000), 1_000_000);
}

#[test]
fn proactive_floor_accepts_tokens_or_percentage() {
    let _lock = crate::storage::lock_test_env();
    let mut manager = CompactionManager::new().with_budget(1_000_000);
    manager.compaction_config = crate::config::CompactionConfig::default();
    manager.turns_since_last_compact = 10;
    manager.token_history = [100_000, 120_000, 149_999].into_iter().collect();
    manager.update_observed_input_tokens(149_999);
    assert!(manager.anti_signals_block(&[]));
    manager.update_observed_input_tokens(150_000);
    assert!(!manager.anti_signals_block(&[]));

    manager.compaction_config.proactive_floor_tokens = 0;
    assert!(manager.anti_signals_block(&[]));
    manager.update_observed_input_tokens(400_000);
    assert!(!manager.anti_signals_block(&[]));

    manager.compaction_config.proactive_floor_tokens = 150_000;
    manager.set_budget(200_000);
    manager.update_observed_input_tokens(79_999);
    assert!(manager.anti_signals_block(&[]));
    manager.update_observed_input_tokens(80_000);
    assert!(!manager.anti_signals_block(&[]));
}

#[test]
fn max_context_tokens_applies_at_construction_and_reloads_before_requests() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    let mut cfg = crate::config::Config::default();
    cfg.compaction.max_context_tokens = 50_000;
    cfg.save().unwrap();
    let mut manager = CompactionManager::new();
    assert_eq!(manager.token_budget(), 50_000);
    manager.set_budget(1_000_000);
    assert_eq!(manager.token_budget(), 50_000);

    cfg.compaction.max_context_tokens = 10_000;
    cfg.save().unwrap();
    manager.ensure_context_fits(&[], Arc::new(MockSummaryProvider));
    assert_eq!(manager.token_budget(), 10_000);

    cfg.compaction.max_context_tokens = 80_000;
    cfg.save().unwrap();
    manager.set_budget(128_000);
    assert_eq!(manager.token_budget(), 80_000);

    cfg.compaction.max_context_tokens = 0;
    cfg.save().unwrap();
    manager.ensure_context_fits(&[], Arc::new(MockSummaryProvider));
    assert_eq!(manager.token_budget(), 128_000);

    // An override replaces the global ceiling, but never exceeds the model.
    cfg.compaction.max_context_tokens = 10_000;
    cfg.save().unwrap();
    manager.set_context_cap_override(Some(200_000));
    assert_eq!(manager.context_cap_override(), Some(200_000));
    assert_eq!(manager.token_budget(), 128_000);
    manager.set_budget(1_000_000);
    assert_eq!(manager.token_budget(), 200_000);
    cfg.compaction.max_context_tokens = 5_000;
    cfg.save().unwrap();
    manager.ensure_context_fits(&[], Arc::new(MockSummaryProvider));
    assert_eq!(manager.token_budget(), 200_000);
    manager.set_context_cap_override(Some(2_000));
    assert_eq!(manager.token_budget(), 2_000);
    manager.set_budget(1_000);
    assert_eq!(manager.token_budget(), 1_000);
    assert_eq!(manager.context_cap_override(), Some(2_000));
    manager.set_budget(128_000);
    manager.set_context_cap_override(Some(0));
    assert_eq!(manager.context_cap_override(), None);
    assert_eq!(manager.token_budget(), 5_000);
    manager.set_context_cap_override(Some(30_000));
    manager.set_context_cap_override(None);
    assert_eq!(manager.token_budget(), 5_000);
}
