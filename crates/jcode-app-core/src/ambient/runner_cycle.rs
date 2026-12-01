//! Purpose: Execute ambient agent cycles and visible fallback.
//! Invariants: Cycle results use existing agent and tool paths.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/runner_cycle.rs
//! ├── crates/jcode-app-core/src/agent.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/runner.rs
//! ├── crates/jcode-app-core/src/tool/ambient.rs
//! ├── crates/jcode-app-core/src/tool/ambient/session_registry.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/memory.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: chrono [runtime]
//! ├── external: std [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/ambient/runner_cycle.rs
//! └── crates/jcode-app-core/src/ambient/runner.rs
use super::*;

impl AmbientRunnerHandle {
    pub(super) async fn set_running_detail(&self, detail: &str) {
        let mut s = self.inner.state.write().await;
        s.status = AmbientStatus::Running {
            detail: detail.to_string(),
        };
        let _ = s.save();
    }

    async fn build_cycle_context(
        &self,
        provider: &Arc<dyn Provider>,
    ) -> anyhow::Result<(String, String)> {
        let state = self.inner.state.read().await.clone();
        let mgr = AmbientManager::new()?;
        let queue_items: Vec<_> = mgr.queue().items().to_vec();
        let memory_manager = MemoryManager::new();
        let graph_health = ambient::gather_memory_graph_health(&memory_manager);
        let recent_sessions = ambient::gather_recent_sessions(state.last_run);
        let feedback_memories = ambient::gather_feedback_memories(&memory_manager);
        let budget = ambient::ResourceBudget {
            provider: provider.name().to_string(),
            tokens_remaining_desc: "unknown (adaptive)".to_string(),
            window_resets_desc: "unknown".to_string(),
            user_usage_rate_desc: "estimated from history".to_string(),
            cycle_budget_desc: "stay under 50k tokens".to_string(),
        };
        let active_sessions = *self.inner.active_user_sessions.read().await;
        let system_prompt = ambient::build_ambient_system_prompt(
            &state,
            &queue_items,
            &graph_health,
            &recent_sessions,
            &feedback_memories,
            &budget,
            active_sessions,
        );
        let initial_message = "Begin your ambient cycle. Check the scheduled queue, assess memory graph health, and plan your work using the `todo` tool.".to_string();
        Ok((system_prompt, initial_message))
    }

    pub(super) async fn run_cycle(
        &self,
        provider: &Arc<dyn Provider>,
    ) -> anyhow::Result<AmbientCycleResult> {
        self.run_cycle_with_visible_launcher(provider, config().ambient.visible, || {
            let jcode_bin =
                std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("jcode"));
            std::process::Command::new("kitty")
                .args([
                    "--title",
                    "🤖 jcode ambient cycle",
                    "-e",
                    &jcode_bin.to_string_lossy(),
                    "ambient",
                    "run-visible",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        })
        .await
    }

    pub(super) async fn run_cycle_with_visible_launcher<F>(
        &self,
        provider: &Arc<dyn Provider>,
        visible: bool,
        launch_visible: F,
    ) -> anyhow::Result<AmbientCycleResult>
    where
        F: FnOnce() -> std::io::Result<std::process::Child> + Send,
    {
        let started_at = Utc::now();
        self.set_running_detail("gathering context").await;
        let (system_prompt, initial_message) = self.build_cycle_context(provider).await?;
        if visible {
            match self
                .run_cycle_visible(
                    started_at,
                    system_prompt.clone(),
                    initial_message.clone(),
                    launch_visible,
                )
                .await?
            {
                VisibleCycleOutcome::Completed(result) => return Ok(*result),
                VisibleCycleOutcome::FallBackHeadless => {}
            }
        }
        self.set_running_detail("setting up tools").await;
        let cycle_provider = provider.fork();
        let registry = tool::Registry::new(cycle_provider.clone()).await;
        registry.register_ambient_tools().await;
        let mut agent = Agent::new(cycle_provider.clone(), registry);
        agent.set_debug(true);
        agent.set_system_prompt(&system_prompt);
        let ambient_session_id = agent.session_id().to_string();
        ambient_tools::register_ambient_session(ambient_session_id.clone());
        ambient_tools::take_cycle_result();
        {
            let mut aq = self.inner.active_cycle_queue.write().await;
            *aq = Some(agent.soft_interrupt_queue());
        }
        self.set_running_detail("running agent").await;
        let run_result = agent.run_once_capture(&initial_message).await;
        if let Some(result) = ambient_tools::take_cycle_result() {
            ambient_tools::unregister_ambient_session(&ambient_session_id);
            let conversation = agent.export_conversation_markdown();
            agent.mark_closed();
            return Ok(AmbientCycleResult {
                started_at,
                ended_at: Utc::now(),
                conversation: Some(conversation),
                ..result
            });
        }
        if run_result.is_err() {
            logging::warn("Ambient cycle: agent error without calling end_ambient_cycle");
        }
        self.set_running_detail("continuation turn").await;
        logging::info("Ambient cycle: sending continuation message (no end_ambient_cycle called)");
        let continuation = "You stopped unexpectedly without calling end_ambient_cycle. \
            If you are done with your work, call end_ambient_cycle with a summary of \
            what you accomplished and schedule your next wake. \
            If you are not done, continue what you were doing.";
        let _ = agent.run_once_capture(continuation).await;
        if let Some(result) = ambient_tools::take_cycle_result() {
            ambient_tools::unregister_ambient_session(&ambient_session_id);
            let conversation = agent.export_conversation_markdown();
            agent.mark_closed();
            return Ok(AmbientCycleResult {
                started_at,
                ended_at: Utc::now(),
                conversation: Some(conversation),
                ..result
            });
        }
        ambient_tools::unregister_ambient_session(&ambient_session_id);
        logging::warn("Ambient cycle: forced end after 2 attempts without end_ambient_cycle");
        let forced = AmbientCycleResult {
            summary: "Cycle ended without calling end_ambient_cycle (forced end after 2 attempts)"
                .to_string(),
            memories_modified: 0,
            compactions: 0,
            proactive_work: None,
            next_schedule: None,
            started_at,
            ended_at: Utc::now(),
            status: CycleStatus::Incomplete,
            conversation: Some(agent.export_conversation_markdown()),
        };
        agent.mark_closed();
        Ok(forced)
    }

    async fn run_cycle_visible<F>(
        &self,
        started_at: chrono::DateTime<Utc>,
        system_prompt: String,
        initial_message: String,
        launch_visible: F,
    ) -> anyhow::Result<VisibleCycleOutcome>
    where
        F: FnOnce() -> std::io::Result<std::process::Child> + Send,
    {
        use crate::ambient::VisibleCycleContext;
        self.set_running_detail("launching visible TUI").await;
        let context = VisibleCycleContext {
            system_prompt,
            initial_message,
        };
        context.save()?;
        if let Ok(result_path) = VisibleCycleContext::result_path() {
            let _ = std::fs::remove_file(&result_path);
        }
        logging::info("Ambient visible: spawning kitty with jcode TUI");
        match launch_visible() {
            Ok(mut child) => {
                self.set_running_detail("waiting for TUI cycle").await;
                let status = tokio::task::spawn_blocking(move || child.wait()).await?;
                match status {
                    Ok(s) => logging::info(&format!("Ambient visible: TUI exited with {}", s)),
                    Err(e) => logging::warn(&format!("Ambient visible: wait error: {}", e)),
                }
                if let Ok(result_path) = VisibleCycleContext::result_path()
                    && result_path.exists()
                    && let Ok(result) =
                        crate::storage::read_json::<AmbientCycleResult>(&result_path)
                {
                    let _ = std::fs::remove_file(&result_path);
                    return Ok(VisibleCycleOutcome::Completed(Box::new(
                        AmbientCycleResult {
                            started_at,
                            ended_at: Utc::now(),
                            ..result
                        },
                    )));
                }
                Ok(VisibleCycleOutcome::Completed(Box::new(
                    AmbientCycleResult {
                        summary: "Visible cycle ended (user closed window)".to_string(),
                        memories_modified: 0,
                        compactions: 0,
                        proactive_work: None,
                        next_schedule: None,
                        started_at,
                        ended_at: Utc::now(),
                        status: CycleStatus::Incomplete,
                        conversation: None,
                    },
                )))
            }
            Err(e) => {
                logging::warn(&format!(
                    "Ambient visible: failed to spawn kitty ({}), falling back to headless",
                    e
                ));
                Ok(VisibleCycleOutcome::FallBackHeadless)
            }
        }
    }
}

enum VisibleCycleOutcome {
    Completed(Box<AmbientCycleResult>),
    FallBackHeadless,
}
