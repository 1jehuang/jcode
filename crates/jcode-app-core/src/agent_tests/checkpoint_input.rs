use super::*;

struct TestHome {
    previous: Option<std::ffi::OsString>,
    _directory: tempfile::TempDir,
}

impl TestHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", directory.path());
        crate::config::Config::invalidate_cache();
        Self {
            previous,
            _directory: directory,
        }
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(home) => crate::env::set_var("JCODE_HOME", home),
            None => crate::env::remove_var("JCODE_HOME"),
        }
        crate::config::Config::invalidate_cache();
    }
}

struct PendingProvider;

#[async_trait]
impl Provider for PendingProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        Ok(Box::pin(futures::stream::pending()))
    }

    fn name(&self) -> &str {
        "checkpoint-pending-fixture"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}

#[tokio::test]
async fn immediately_cancelled_prompts_remain_visible_in_rewind_history() {
    let _env = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let mut agent = Agent::new(Arc::new(PendingProvider), Registry::empty());
    let (tx, _rx) = tokio_mpsc::unbounded_channel();

    for prompt in [
        "first promptly interrupted prompt",
        "second promptly interrupted prompt",
    ] {
        {
            let turn = agent.run_once_streaming_mpsc(prompt, vec![], None, tx.clone());
            tokio::pin!(turn);
            assert!(futures::poll!(&mut turn).is_pending());
        }

        let prompts = agent
            .rewind_checkpoints()
            .unwrap()
            .into_iter()
            .filter(|checkpoint| {
                checkpoint.target_kind == jcode_session_types::RewindTargetKind::UserPrompt
            })
            .map(|checkpoint| checkpoint.prompt)
            .collect::<Vec<_>>();
        assert!(prompts.iter().any(|saved| saved == prompt), "{prompts:?}");
    }

    let prompts = agent
        .rewind_checkpoints()
        .unwrap()
        .into_iter()
        .filter(|checkpoint| {
            checkpoint.target_kind == jcode_session_types::RewindTargetKind::UserPrompt
        })
        .map(|checkpoint| checkpoint.prompt)
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        vec![
            "first promptly interrupted prompt".to_string(),
            "second promptly interrupted prompt".to_string(),
        ]
    );
}

#[tokio::test]
async fn automatic_input_does_not_fail_checkpoint_binding() {
    let _env = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let mut agent = Agent::new(Arc::new(BoundSavedAccountProvider), Registry::empty());
    let prompts = [
        crate::todo::build_auto_poke_message(2),
        crate::todo::TODO_LONG_SESSION_REVIEW_MESSAGE.to_string(),
        "<system-reminder>Continue after reload.</system-reminder>".into(),
        "[Scheduled task]\nRun the scheduled check.".into(),
        "[NOTIFICATION]\nYou received 1 notification(s) from other agents working in this codebase:\n\nReady.".into(),
    ];
    for prompt in prompts {
        agent
            .append_user_context_message(&prompt, vec![])
            .unwrap_or_else(|error| panic!("automatic input was rejected: {error}: {prompt}"));
    }
    assert!(agent.rewind_checkpoints().unwrap().is_empty());
    let boundary = agent.session.messages.len();
    agent
        .append_user_context_message("real human follow-up", vec![])
        .unwrap();
    let checkpoints = agent.rewind_checkpoints().unwrap();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].prompt, "real human follow-up");
    assert_eq!(checkpoints[0].message_index, boundary);
    assert!(checkpoints[0].can_restore_files);
}

struct ContinuationProvider(Arc<std::sync::atomic::AtomicUsize>);

struct BindingFailureProvider {
    delegate: ContinuationProvider,
    history: std::sync::Mutex<Option<std::path::PathBuf>>,
    failed_binding: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl Provider for BindingFailureProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        session_id: Option<&str>,
    ) -> Result<EventStream> {
        self.delegate
            .complete(messages, tools, system, session_id)
            .await
    }

    fn reasoning_effort(&self) -> Option<String> {
        if let Some(path) = self.history.lock().unwrap().as_ref()
            && let Ok(bytes) = std::fs::read(path)
            && serde_json::from_slice::<serde_json::Value>(&bytes).is_ok()
        {
            // Runs after capture and before binding in all three real turn entry points.
            std::fs::write(path, b"binding-sidecar-failure").unwrap();
            self.failed_binding
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        None
    }

    fn name(&self) -> &str {
        self.delegate.name()
    }

    fn fork(&self) -> Arc<dyn Provider> {
        self.delegate.fork()
    }
}

#[tokio::test]
async fn checkpoint_binding_errors_do_not_block_turn_entry_points() {
    use sha2::Digest;
    let _env = crate::storage::lock_test_env();
    let _home = TestHome::new();
    for entry in 0..3 {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let provider = Arc::new(BindingFailureProvider {
            delegate: ContinuationProvider(calls.clone()),
            history: std::sync::Mutex::new(None),
            failed_binding: std::sync::atomic::AtomicBool::new(false),
        });
        let mut agent = Agent::new(provider.clone(), Registry::empty());
        let key = sha2::Sha256::digest(agent.session_id().as_bytes());
        let key: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        *provider.history.lock().unwrap() = Some(
            crate::storage::jcode_dir()
                .unwrap()
                .join("sessions/file-history")
                .join(key)
                .join("history.json"),
        );
        let result = match entry {
            0 => agent.run_once("real human prompt").await,
            1 => agent
                .run_once_capture("real human prompt")
                .await
                .map(|_| ()),
            _ => {
                let (tx, _rx) = tokio_mpsc::unbounded_channel();
                agent
                    .run_once_streaming_mpsc("real human prompt", vec![], None, tx)
                    .await
            }
        };
        assert!(
            provider
                .failed_binding
                .load(std::sync::atomic::Ordering::SeqCst)
        );
        result.unwrap_or_else(|error| {
            panic!("entry {entry} rejected an optional checkpoint: {error:#}")
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let saved = crate::session::Session::load(agent.session_id()).unwrap();
        assert!(
            saved
                .messages
                .iter()
                .any(|message| message.role == Role::User)
        );
    }
}

#[tokio::test]
async fn jarvis_input_keeps_rewind_boundaries_for_direct_and_queued_turns() {
    let _env = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let mut agent = Agent::new(
        Arc::new(ContinuationProvider(Arc::new(
            std::sync::atomic::AtomicUsize::new(0),
        ))),
        Registry::empty(),
    );
    agent
        .run_once_capture_with_display_role(
            "spoken request",
            Some(crate::session::StoredDisplayRole::JarvisUser),
        )
        .await
        .unwrap();
    agent.queue_soft_interrupt(
        "spoken follow-up".into(),
        vec![],
        false,
        SoftInterruptSource::JarvisUser,
    );
    agent.inject_soft_interrupts();
    let (tx, _rx) = tokio_mpsc::unbounded_channel();
    agent
        .run_once_streaming_mpsc_with_display_role(
            "spoken streaming request",
            vec![],
            None,
            tx,
            Some(crate::session::StoredDisplayRole::JarvisUser),
        )
        .await
        .unwrap();
    let prompts = agent
        .rewind_checkpoints()
        .unwrap()
        .into_iter()
        .filter(|checkpoint| {
            checkpoint.target_kind == jcode_session_types::RewindTargetKind::UserPrompt
        })
        .map(|checkpoint| checkpoint.prompt)
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        [
            "spoken request",
            "spoken follow-up",
            "spoken streaming request"
        ]
    );
}

#[async_trait]
impl Provider for ContinuationProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Box::pin(futures::stream::iter([
            Ok(StreamEvent::TextDelta("continued".into())),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }
    fn name(&self) -> &str {
        "checkpoint-continuation-fixture"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self(self.0.clone()))
    }
}

#[tokio::test]
async fn automatic_continuations_reach_provider_through_all_turn_entry_points() {
    let _env = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut agent = Agent::new(
        Arc::new(ContinuationProvider(calls.clone())),
        Registry::empty(),
    );
    let prompt = crate::todo::build_auto_poke_message(2);
    agent.run_once(&prompt).await.unwrap();
    assert_eq!(agent.run_once_capture(&prompt).await.unwrap(), "continued");
    let (tx, mut rx) = tokio_mpsc::unbounded_channel();
    agent
        .run_once_streaming_mpsc(&prompt, vec![], None, tx)
        .await
        .unwrap();
    assert!(
        rx.try_recv().is_ok(),
        "streaming continuation must emit events"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    let targets = agent.rewind_checkpoints().unwrap();
    assert_eq!(
        targets.len(),
        3,
        "visible assistant replies remain targetable"
    );
    assert!(
        targets.iter().all(|target| {
            target.target_kind == jcode_session_types::RewindTargetKind::AssistantMessage
                && !target.can_restore_files
        }),
        "automatic inputs must not become human/file checkpoints"
    );
}

#[tokio::test]
async fn automatic_inputs_do_not_evict_human_snapshots_or_lose_image_boundaries() {
    let _env = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let mut agent = Agent::new(Arc::new(BoundSavedAccountProvider), Registry::empty());
    agent
        .append_user_context_message("keep this checkpoint", vec![])
        .unwrap();
    let prompt = crate::todo::build_auto_poke_message(2);
    for _ in 0..105 {
        agent.append_user_context_message(&prompt, vec![]).unwrap();
    }
    let images = vec![("image/png".into(), "AA==".into())];
    let boundary = agent.session.messages.len();
    agent
        .append_user_context_message("", images.clone())
        .unwrap();
    let targets = agent.rewind_checkpoints().unwrap();
    assert_eq!(targets.len(), 2);
    assert!(
        targets
            .iter()
            .all(|checkpoint| checkpoint.can_restore_files)
    );
    assert_eq!(targets[1].message_index, boundary);
    let restored = agent
        .rewind_checkpoint(
            &targets[1].id,
            jcode_session_types::RewindMode::ConversationOnly,
        )
        .await
        .unwrap();
    assert_eq!(restored.images, images);
    assert_eq!(agent.session.messages.len(), boundary);
}

#[tokio::test]
async fn unreadable_file_history_does_not_block_a_prompt() {
    use sha2::Digest;
    let _env = crate::storage::lock_test_env();
    let _home = TestHome::new();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut agent = Agent::new(
        Arc::new(ContinuationProvider(calls.clone())),
        Registry::empty(),
    );
    // Stands in for any sidecar `load` rejects, such as an interrupted
    // mutation that conflicts with an external edit.
    let key: String = sha2::Sha256::digest(agent.session_id().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let dir = crate::storage::jcode_dir()
        .unwrap()
        .join("sessions/file-history")
        .join(key);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("history.json"), b"not json").unwrap();

    agent.run_once("real human prompt").await.unwrap();

    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}
