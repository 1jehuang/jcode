use super::*;

#[tokio::test]
async fn rewind_preserves_newer_creation_policy_across_checkpoint_undo_and_reload() {
    let _env = crate::storage::lock_test_env();
    let _home = AssistantRewindHome::new();
    use jcode_session_types::RewindMode;

    for mode in [
        Some(RewindMode::ConversationOnly),
        Some(RewindMode::FilesOnly),
        Some(RewindMode::ConversationAndFiles),
        None,
    ] {
        let mut agent = Agent::new(Arc::new(BoundSavedAccountProvider), Registry::empty());
        agent.add_message(Role::User, vec![rewind_text("retained input")]);
        agent.add_message(Role::Assistant, vec![rewind_text("retained answer")]);
        let checkpoint = agent
            .session
            .create_rewind_checkpoint("old checkpoint")
            .unwrap();
        let input = agent.add_message(Role::User, vec![rewind_text("old checkpoint")]);
        agent
            .session
            .bind_rewind_checkpoint(&checkpoint.id, &input)
            .unwrap();
        agent.add_message(Role::Assistant, vec![rewind_text("discarded answer")]);
        assert!(agent.session.tool_allowlist.is_none());
        agent.session.save().unwrap();

        // The checkpoint predates the current restriction and must not restore its policy.
        agent
            .set_creation_tool_allowlist(vec!["read".into()])
            .unwrap();
        agent.set_system_prompt("current restricted session prompt");
        match mode {
            Some(mode) => {
                agent.rewind_checkpoint(&checkpoint.id, mode).await.unwrap();
            }
            None => {
                assert_eq!(agent.rewind_to_message(2).unwrap(), 2);
                assert_eq!(agent.undo_rewind().unwrap(), 2);
            }
        }
        let session_id = agent.session_id().to_owned();
        for reload in [false, true] {
            if reload {
                agent.restore_session(&session_id).unwrap();
            }
            assert_eq!(agent.session.tool_allowlist, Some(vec!["read".into()]));
            assert_eq!(
                agent.session.system_prompt.as_deref(),
                Some("current restricted session prompt")
            );
            assert!(crate::tool::creation_allows(&session_id, "read"));
            assert!(!crate::tool::creation_allows(&session_id, "write"));
            let persisted = Session::load(&session_id).unwrap();
            assert_eq!(persisted.tool_allowlist, agent.session.tool_allowlist);
            assert_eq!(persisted.system_prompt, agent.session.system_prompt);
        }
    }
}

struct InputLimitedResetProvider;
#[async_trait]
impl Provider for InputLimitedResetProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("metadata control must not request inference")
    }
    fn name(&self) -> &str {
        "reset-context-test"
    }
    fn context_window(&self) -> usize {
        20_000
    }
    fn input_token_limit(&self) -> usize {
        12_000
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}

#[test]
fn rewind_keeps_operator_context_settings_and_uses_the_input_budget() {
    let _env = crate::storage::lock_test_env();
    let home = AssistantRewindHome::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for (cap, global, provider_cap, expected) in [
            (Some(4000), 16_000, Some(8000), 4000),
            (None, 16_000, Some(8000), 8000),
            (None, 0, None, 12_000),
        ] {
            let mut config =
                format!("[compaction]\nmode = \"reactive\"\nmax_context_tokens = {global}\n");
            if let Some(value) = provider_cap {
                config += &format!(
                    "[compaction.providers.reset-context-test]\nmax_context_tokens = {value}\n"
                );
            }
            std::fs::write(home._dir.path().join("config.toml"), config).unwrap();
            crate::config::Config::invalidate_cache();
            let mut agent = Agent::new(Arc::new(InputLimitedResetProvider), Registry::empty());
            let checkpoint = agent
                .session
                .create_rewind_checkpoint("discard this input")
                .unwrap();
            let input = agent.add_message(Role::User, vec![rewind_text("discard this input")]);
            agent
                .session
                .bind_rewind_checkpoint(&checkpoint.id, &input)
                .unwrap();
            agent.session.save().unwrap();
            agent.set_context_cap(cap).await.unwrap();
            agent
                .set_compaction_mode(crate::config::CompactionMode::Proactive)
                .await
                .unwrap();
            agent
                .rewind_checkpoint(
                    &checkpoint.id,
                    jcode_session_types::RewindMode::ConversationOnly,
                )
                .await
                .unwrap();
            let compaction = agent.registry.compaction();
            let manager = compaction.read().await;
            assert_eq!(
                manager.context_cap_override(),
                cap,
                "rewind lost the session cap"
            );
            assert_eq!(manager.active_provider(), Some("reset-context-test"));
            assert_eq!(manager.mode(), crate::config::CompactionMode::Proactive);
            assert_eq!(
                manager.token_budget(),
                expected,
                "reset must combine the input limit and retained operator cap"
            );
        }
    });
}

struct BlockingHold {
    release: Option<std::sync::mpsc::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}
impl BlockingHold {
    async fn new() -> Self {
        let (release, wait) = std::sync::mpsc::channel();
        let (started, ready) = tokio::sync::oneshot::channel();
        let task = tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            let _ = wait.recv();
        });
        ready.await.unwrap();
        Self {
            release: Some(release),
            task,
        }
    }
    async fn finish(mut self) {
        self.release.take().unwrap().send(()).unwrap();
        (&mut self.task).await.unwrap();
    }
}
impl Drop for BlockingHold {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}

#[test]
fn cancelled_write_keeps_queued_mutation_lock_and_activity() {
    check_cancelled_file_tool(false);
}

#[test]
fn cancelled_remove_keeps_queued_mutation_lock_and_activity() {
    check_cancelled_file_tool(true);
}

fn check_cancelled_file_tool(remove: bool) {
    let _env = crate::storage::lock_test_env();
    let _home = AssistantRewindHome::new();
    let work = tempfile::tempdir().unwrap();
    // These outlive the runtime and any queued job, including on assertion failure.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(cancelled_file_tool_case(work.path(), remove));
}

async fn cancelled_file_tool_case(work: &std::path::Path, remove: bool) {
    let path = work.join(if remove { "remove.txt" } else { "write.txt" });
    std::fs::write(&path, b"original").unwrap();
    let registry = Registry::new(Arc::new(BoundSavedAccountProvider)).await;
    let mut agent = Agent::new(Arc::new(BoundSavedAccountProvider), registry.clone());
    agent.set_memory_enabled(false);
    let checkpoint = agent
        .session
        .create_rewind_checkpoint("tracked changes")
        .unwrap();
    let input = agent.add_message(Role::User, vec![rewind_text("tracked changes")]);
    agent
        .session
        .bind_rewind_checkpoint(&checkpoint.id, &input)
        .unwrap();
    agent.session.save().unwrap();
    let context = || crate::tool::ToolContext {
        session_id: agent.session_id().into(),
        message_id: "test".into(),
        tool_call_id: "queued-file-tool".into(),
        working_dir: Some(work.to_owned()),
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::Direct,
    };
    registry
        .execute(
            "write",
            serde_json::json!({"file_path":path,"content":"tracked before cancellation"}),
            context(),
        )
        .await
        .unwrap();
    let (tool, input, reads) = if remove {
        (
            "apply_patch",
            serde_json::json!({"patch_text":format!("*** Begin Patch\n*** Delete File: {}\n*** End Patch",path.display())}),
            2,
        )
    } else {
        (
            "write",
            serde_json::json!({"file_path":path,"content":"late queued mutation"}),
            1,
        )
    };
    let mut operation = Box::pin(registry.execute(tool, input, context()));
    let mut hold = BlockingHold::new().await;
    // Finish each preimage read, then keep the actual mutation queued.
    for _ in 0..reads {
        assert!(futures::poll!(operation.as_mut()).is_pending());
        let read_finished = tokio::task::spawn_blocking(|| ());
        hold.finish().await;
        read_finished.await.unwrap();
        hold = BlockingHold::new().await;
    }
    assert!(futures::poll!(operation.as_mut()).is_pending());
    drop(operation);
    let mut probe = Box::pin(crate::file_history::lock(&path));
    let retained_lock = match futures::poll!(probe.as_mut()) {
        std::task::Poll::Pending => true,
        std::task::Poll::Ready(guard) => {
            drop(guard);
            false
        }
    };
    drop(probe);
    let idle =
        crate::runtime_activity::global().try_idle_sessions(&std::collections::BTreeSet::from([
            agent.session_id().to_owned(),
        ]));
    let retained_activity = idle.is_none();
    drop(idle);
    let mut restore = Box::pin(
        agent
            .session
            .rewind_checkpoint(&checkpoint.id, jcode_session_types::RewindMode::FilesOnly),
    );
    let restore_waited = futures::poll!(restore.as_mut()).is_pending();
    drop(restore);
    hold.finish().await;
    tokio::task::spawn_blocking(|| ()).await.unwrap();
    let late_state = std::fs::read(&path).ok();
    agent
        .session
        .rewind_checkpoint(&checkpoint.id, jcode_session_types::RewindMode::FilesOnly)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_eq!(
        late_state,
        if remove {
            None
        } else {
            Some(b"late queued mutation".to_vec())
        },
        "fixture did not queue its real mutation"
    );
    assert!(
        retained_lock,
        "cancelled {tool} released its lock while its actual mutation was queued"
    );
    assert!(
        retained_activity,
        "cancelled {tool} released session activity before its mutation finished"
    );
    assert!(
        restore_waited,
        "rewind completed before the queued {tool} mutation"
    );
}
