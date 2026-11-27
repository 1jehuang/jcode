//! Activate the adaptive coordinator at the real Jcode turn boundary. The
//! Lead remains the original Agent, with its conversation and normal tools.
use super::*;
use futures::FutureExt;
use std::panic::AssertUnwindSafe;

impl Agent {
    pub(super) fn work_mode_applies(&self) -> bool {
        // Legacy, already-spawned children may drain when the user switches
        // modes. Never recursively turn one into an adaptive coordinator.
        self.session.parent_id.is_none()
            && crate::config::config().agents.work_mode.mode == crate::config::WorkMode::Multi
    }

    pub(super) async fn run_interactive_or_work_mode(&mut self, events: mpsc::UnboundedSender<ServerEvent>) -> Result<()> {
        if !self.work_mode_applies() { return self.run_turn_streaming_mpsc(events).await; }
        anyhow::ensure!(!self.session_lease_blocked(), "Session cannot run on this host");
        let config = crate::config::config().agents.work_mode.clone();
        let session = self.session.id.clone();
        let (turn, provider) = crate::work_mode::Turn::begin(
            &session, config, self.provider_handle(), self.session.route_api_method.as_deref(),
            self.working_dir().map(std::path::Path::new), events.clone(),
        ).map_err(|error| anyhow::anyhow!("Multi-Agent stopped: {error:#}"))?;

        // The main route and provider-specific resume handle are unchanged on
        // disk. The short-lived pinned provider owns this turn only. No user
        // model change can interleave while the Agent holds its turn lease.
        let main = std::mem::replace(&mut self.provider, provider);
        let old_resume = self.provider_session_id.take();
        let old_persisted_resume = self.session.provider_session_id.clone();
        let old_tools = self.locked_tools.take();
        let old_deferred = self.locked_tools_native_deferred;
        let old_late_resolved = self.mcp_late_register_resolved;
        self.refresh_compaction_budget();

        let execution = AssertUnwindSafe(async {
            let tools = self.build_filtered_tool_definitions_raw().await;
            anyhow::ensure!(tools.iter().any(|tool| tool.name == "work_mode"),
                "The work_mode tool is disabled by the active tool policy. Enable it or select Single/Team.");
            let result = jcode_provider_core::with_pinned_route(self.run_turn_streaming_mpsc(events.clone())).await;
            if let Err(error) = &result
                && !self.is_graceful_shutdown()
                && self.last_message_role() == Some(Role::User)
                && jcode_provider_core::classify_failover_error_message(&format!("{error:#}")).should_failover()
                && let Some((selector, replacement)) = turn.fallback() {
                turn.note_fallback(selector)?;
                self.provider = replacement;
                self.provider_session_id = None;
                self.locked_tools = None;
                self.refresh_compaction_budget();
                jcode_provider_core::with_pinned_route(self.run_turn_streaming_mpsc(events.clone())).await?;
            } else {
                result?;
            }
            if let Some(problem) = turn.completion_problem().await? { anyhow::bail!("{problem}"); }
            turn.finish_turn()?;
            Ok(())
        }).catch_unwind().await;

        self.provider = main;
        self.provider_session_id = old_resume;
        self.session.provider_session_id = old_persisted_resume;
        self.locked_tools = old_tools;
        self.locked_tools_native_deferred = old_deferred;
        self.mcp_late_register_resolved = old_late_resolved;
        self.refresh_compaction_budget();
        match execution {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                let reason = crate::util::format_error_chain(&error);
                turn.failure(&reason);
                Err(anyhow::anyhow!("Multi-Agent stopped: {reason}"))
            }
            Err(panic) => {
                turn.failure("Lead runtime panicked; saved work remains available");
                std::panic::resume_unwind(panic)
            }
        }
    }

    pub(super) async fn run_work_mode_headless(&mut self, print: bool) -> Result<String> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let consumer = tokio::spawn(async move {
            let mut text = String::new();
            while let Some(event) = rx.recv().await {
                if let ServerEvent::TextDelta { text: chunk } = event {
                    if print { let _ = std::io::stdout().lock().write_all(chunk.as_bytes()); }
                    text.push_str(&chunk);
                }
            }
            if print { crate::terminal_println!(); }
            text
        });
        let result = self.run_interactive_or_work_mode(tx).await;
        let text = consumer.await?;
        result?;
        Ok(text)
    }
}
