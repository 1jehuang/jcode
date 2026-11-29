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
            && matches!(
                crate::config::config().agents.work_mode.mode,
                crate::config::WorkMode::Multi | crate::config::WorkMode::Auto
            )
    }

    pub(super) async fn run_interactive_or_work_mode(&mut self, events: mpsc::UnboundedSender<ServerEvent>) -> Result<()> {
        if !self.work_mode_applies() { return self.run_turn_streaming_mpsc(events).await; }
        anyhow::ensure!(!self.session_lease_blocked(), "Session cannot run on this host");
        let config = crate::config::config().agents.work_mode.clone();
        let mode_label = if config.mode == crate::config::WorkMode::Auto {
            "Auto Mode"
        } else {
            "Multi-Agent"
        };
        let max_lead_failovers = if config.mode == crate::config::WorkMode::Auto {
            // Auto Mode owns quota recovery: attempt catalog fallbacks even when
            // no explicit fallback Lead was configured.
            config.fallback_leads.len().max(2)
        } else {
            config.fallback_leads.len()
        };
        let session = self.session.id.clone();
        let initial_prompt = self.latest_user_prompt_snippet();
        let (turn, provider) = crate::work_mode::Turn::begin_with_prompt(
            &session, config, self.provider_handle(), self.session.route_api_method.as_deref(),
            self.working_dir().map(std::path::Path::new), events.clone(),
            initial_prompt.as_deref(),
        ).map_err(|error| anyhow::anyhow!("{mode_label} stopped: {error:#}"))?;

        // The main route and provider-specific resume handle are unchanged on
        // disk. The short-lived pinned provider owns this turn only. No user
        // model change can interleave while the Agent holds its turn lease.
        let main = std::mem::replace(&mut self.provider, provider);
        let old_resume = self.provider_session_id.take();
        let old_persisted_resume = self.session.provider_session_id.clone();
        let old_tools = self.locked_tools.take();
        let old_deferred = self.locked_tools_native_deferred;
        let old_allow_swarm = self.locked_tools_allow_swarm;
        let old_late_resolved = self.mcp_late_register_resolved;
        self.refresh_compaction_budget();

        let execution = AssertUnwindSafe(async {
            let tools = self.build_filtered_tool_definitions_raw().await;
            anyhow::ensure!(tools.iter().any(|tool| tool.name == "work_mode"),
                "The work_mode tool is disabled by the active tool policy. Enable it or select Single/Team.");
            let mut failovers_used = 0usize;
            loop {
                let result = jcode_provider_core::with_pinned_route(self.run_turn_streaming_mpsc(events.clone())).await;
                match result {
                    Ok(()) => break,
                    Err(error) => {
                        let reason = format!("{error:#}");
                        if !self.is_graceful_shutdown()
                            && failovers_used < max_lead_failovers
                            && crate::work_mode::is_limit_error_message(&reason)
                        {
                            let previous_lead = turn.active_lead_route();
                            turn.record_lead_limit(&reason);
                            turn.suspend_or_drain_for_lead_failover().await?;
                            if let Some((selector, replacement)) = turn.fallback() {
                                failovers_used += 1;
                                turn.note_fallback(selector.clone())?;
                                let handoff_msg = turn.failover_handoff_summary(&selector, &previous_lead);
                                self.provider = replacement;
                                self.provider_session_id = None;
                                self.locked_tools = None;
                                self.refresh_compaction_budget();
                                self.append_turn_system_reminder(&handoff_msg)?;
                                continue;
                            }
                        }
                        if crate::work_mode::is_limit_error_message(&reason) && failovers_used == 0 {
                            // Keep the provider detail, but make the next step explicit
                            // instead of surfacing only a raw quota payload.
                            return Err(anyhow::anyhow!(
                                "{mode_label} stopped: no eligible Lead route remains for this billing policy (detail: {}). Run /model to pick an available model, /mode set fallback-leads <route> to pin one, or retry after the provider quota resets.",
                                crate::work_mode::compact_error_detail(&reason)
                            ));
                        }
                        return Err(error);
                    }
                }
            }
            if let Some(problem) = turn.completion_problem().await? {
                turn.failure(&problem);
                anyhow::bail!("{mode_label} incomplete: {problem}");
            }
            if let Some(reason) = turn.blocked_reason() {
                anyhow::bail!("{mode_label} blocked: {reason}");
            }
            turn.finish_turn()?;
            Ok(())
        }).catch_unwind().await;

        self.provider = main;
        self.provider_session_id = old_resume;
        self.session.provider_session_id = old_persisted_resume;
        self.locked_tools = old_tools;
        self.locked_tools_native_deferred = old_deferred;
        self.locked_tools_allow_swarm = old_allow_swarm;
        self.mcp_late_register_resolved = old_late_resolved;
        self.refresh_compaction_budget();
        match execution {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                let reason = crate::util::format_error_chain(&error);
                if crate::work_mode::is_completion_error(&reason) { return Err(error); }
                turn.failure(&reason);
                Err(anyhow::anyhow!("{mode_label} stopped: {reason}"))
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

    fn latest_user_prompt_snippet(&self) -> Option<String> {
        self.session
            .messages
            .iter()
            .rev()
            .find(|msg| msg.role == crate::message::Role::User)
            .map(|msg| {
                let mut text = String::new();
                for block in &msg.content {
                    if let crate::message::ContentBlock::Text { text: chunk, .. } = block {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(chunk);
                        if text.len() >= 1_600 {
                            break;
                        }
                    }
                }
                text.chars().take(1_600).collect()
            })
            .filter(|s: &String| !s.trim().is_empty())
    }
}
