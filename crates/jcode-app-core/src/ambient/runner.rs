//! Purpose: Drive ambient polling and expose shared runner lifecycle.
//! Invariants: Direct schedules remain serviceable with ambient disabled.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/runner.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/runner_cycle.rs
//! ├── crates/jcode-app-core/src/ambient/runner_delivery.rs
//! ├── crates/jcode-app-core/src/ambient/runner_projection.rs
//! ├── crates/jcode-app-core/src/ambient/runner_tests.rs
//! ├── crates/jcode-app-core/src/ambient/workflow_mirror.rs
//! ├── crates/jcode-app-core/src/ambient_scheduler.rs
//! ├── crates/jcode-app-core/src/channel.rs
//! ├── crates/jcode-app-core/src/notifications.rs
//! ├── crates/jcode-app-core/src/tool/ambient.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/safety.rs
//! ├── external: chrono [runtime]
//! ├── external: jcode-agent-runtime [runtime]
//! ├── external: std [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/ambient/runner.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/runner_cycle.rs
//! ├── crates/jcode-app-core/src/ambient/runner_delivery.rs
//! ├── crates/jcode-app-core/src/ambient/runner_durable_tests.rs
//! ├── crates/jcode-app-core/src/ambient/runner_live_delivery_tests.rs
//! ├── crates/jcode-app-core/src/ambient/runner_projection.rs
//! └── crates/jcode-app-core/src/ambient/runner_tests.rs
#![cfg_attr(test, allow(clippy::await_holding_lock))]

//! Background ambient mode runner.
//!
//! Spawned by the server when ambient mode is enabled. Manages the lifecycle of
//! ambient cycles: scheduling, spawning agent sessions, handling results, and
//! providing status for the TUI widget and debug socket.

use crate::agent::Agent;
use crate::ambient::{
    self, AmbientCycleResult, AmbientLock, AmbientManager, AmbientState, AmbientStatus,
    CycleStatus, ScheduleTarget, ScheduledItem,
};
use crate::ambient_scheduler::{AdaptiveScheduler, AmbientSchedulerConfig};
use crate::config::config;
use crate::logging;
use crate::memory::MemoryManager;
use crate::notifications::NotificationDispatcher;
use crate::provider::Provider;
use crate::safety::SafetySystem;
use crate::session::Session;
use crate::tool;
use crate::tool::ambient as ambient_tools;
use chrono::Utc;
use jcode_agent_runtime::{SoftInterruptMessage, SoftInterruptQueue, SoftInterruptSource};
use std::sync::Arc;
use tokio::sync::{Notify, RwLock};

#[path = "runner_cycle.rs"]
mod cycle;
#[path = "runner_delivery.rs"]
mod delivery;
#[path = "runner_projection.rs"]
mod projection;

const MAX_IDLE_POLL_SECS: u64 = 30;

/// Re-read enabled on each loop iteration, without overriding an explicit stop.
/// Config edits take effect on the next wake, not on the config cache's cadence.
fn ambient_allowed(status: &AmbientStatus) -> bool {
    config().ambient.enabled && !matches!(status, AmbientStatus::Disabled)
}

/// Shared ambient runner state, accessible from the server, debug socket, and TUI.
#[derive(Clone)]
pub struct AmbientRunnerHandle {
    inner: Arc<AmbientRunnerInner>,
}

struct AmbientRunnerInner {
    /// Current snapshot of ambient state (for queries)
    state: RwLock<AmbientState>,
    /// Queue item count for widget
    queue_count: RwLock<usize>,
    /// Next queue item context preview
    next_queue_preview: RwLock<Option<String>>,
    /// Wake notify (nudge the loop to re-check sooner)
    wake_notify: Notify,
    /// Whether the runner loop is active
    running: RwLock<bool>,
    /// Safety system shared with ambient tools
    safety: Arc<SafetySystem>,
    /// Notification dispatcher for push/email/desktop alerts
    notifier: NotificationDispatcher,
    /// Number of active user sessions (for pause logic)
    active_user_sessions: RwLock<usize>,
    /// Daemon-owned workflow store, opened lazily beside the scheduled queue.
    workflows: std::sync::Mutex<Option<ambient::workflow_mirror::WorkflowMirror>>,
    /// Soft interrupt queue for the currently-running ambient agent (if any).
    /// Telegram replies push messages here so they arrive mid-cycle.
    active_cycle_queue: RwLock<Option<SoftInterruptQueue>>,
}

impl AmbientRunnerHandle {
    pub fn new(safety: Arc<SafetySystem>) -> Self {
        let state = AmbientState::load().unwrap_or_default();
        Self {
            inner: Arc::new(AmbientRunnerInner {
                state: RwLock::new(state),
                queue_count: RwLock::new(0),
                next_queue_preview: RwLock::new(None),
                wake_notify: Notify::new(),
                running: RwLock::new(false),
                safety,
                notifier: NotificationDispatcher::new(),
                active_user_sessions: RwLock::new(0),
                workflows: std::sync::Mutex::new(None),
                active_cycle_queue: RwLock::new(None),
            }),
        }
    }

    /// Nudge the ambient loop to check sooner (e.g., after session close/crash).
    pub fn nudge(&self) {
        self.inner.wake_notify.notify_one();
    }

    /// Check if the runner loop is active.
    pub async fn is_running(&self) -> bool {
        *self.inner.running.read().await
    }

    /// Get current ambient state snapshot.
    pub async fn state(&self) -> AmbientState {
        self.inner.state.read().await.clone()
    }

    /// Get a reference to the safety system (for debug socket permission commands).
    pub fn safety(&self) -> &Arc<SafetySystem> {
        &self.inner.safety
    }

    /// Inject a message from an external channel (Telegram, Discord, etc.)
    /// into the active ambient cycle as a user message.
    /// If a cycle is running, the message goes in via soft interrupt (immediate).
    /// If no cycle is running, the message is saved as a directive and a cycle is triggered.
    /// Returns true if injected into active cycle, false if queued as directive.
    pub async fn inject_message(&self, text: &str, source: &str) -> bool {
        let queue = self.inner.active_cycle_queue.read().await;
        if let Some(ref q) = *queue
            && let Ok(mut q) = q.lock()
        {
            q.push(SoftInterruptMessage {
                content: format!("[{} message from user]\n{}", source, text),
                images: Vec::new(),
                urgent: false,
                source: SoftInterruptSource::User,
                client_id: None,
            });
            logging::info(&format!(
                "{} message injected into active ambient cycle: {}",
                source,
                crate::util::truncate_str(text, 60)
            ));
            return true;
        }
        drop(queue);

        // No active cycle — save as directive and trigger a wake
        let source_id = format!("{}_{}", source, chrono::Utc::now().timestamp());
        if let Err(e) = ambient::add_directive(text.to_string(), source_id) {
            logging::error(&format!("Failed to save {} directive: {}", source, e));
        }
        self.trigger().await;
        false
    }

    /// Manually trigger an ambient cycle (returns immediately, cycle runs async).
    pub async fn trigger(&self) {
        // Set status to idle so should_run returns true
        let mut state = self.inner.state.write().await;
        if matches!(
            state.status,
            AmbientStatus::Scheduled { .. } | AmbientStatus::Idle
        ) {
            state.status = AmbientStatus::Idle;
        }
        drop(state);
        self.inner.wake_notify.notify_one();
    }

    /// Stop the ambient loop.
    pub async fn stop(&self) {
        let mut state = self.inner.state.write().await;
        state.status = AmbientStatus::Disabled;
        let _ = state.save();
        drop(state);
        self.inner.wake_notify.notify_one();
    }

    /// Start (or restart) the ambient loop. If the loop exited due to Disabled
    /// status, this resets the state to Idle and spawns a new loop task.
    pub async fn start(&self, provider: Arc<dyn Provider>) -> bool {
        let already_running = *self.inner.running.read().await;
        if already_running {
            return false;
        }
        {
            let mut state = self.inner.state.write().await;
            state.status = AmbientStatus::Idle;
            let _ = state.save();
        }
        let handle = self.clone();
        tokio::spawn(async move {
            handle.run_loop(provider).await;
        });
        true
    }

    /// Start the background ambient loop. Call from a tokio::spawn.
    pub async fn run_loop(self, provider: Arc<dyn Provider>) {
        {
            let mut running = self.inner.running.write().await;
            *running = true;
        }
        logging::info("Ambient runner: starting background loop");

        // Spawn reply pollers only when ambient mode is enabled at startup; scheduled
        // session-targeted scheduled tasks should still work without the ambient-only reply
        // infrastructure.
        if config().ambient.enabled {
            let safety_config = config().safety.clone();
            if safety_config.email_reply_enabled
                && safety_config.email_imap_host.is_some()
                && safety_config.email_enabled
            {
                let imap_config = safety_config.clone();
                tokio::spawn(async move {
                    crate::notifications::imap_reply_loop(imap_config).await;
                });
                logging::info("Ambient runner: IMAP reply poller spawned");
            }

            // Spawn reply pollers for all configured message channels
            // (Telegram, Discord, etc.)
            let channel_registry = crate::channel::ChannelRegistry::from_config(&safety_config);
            channel_registry.spawn_reply_loops(&self);
        }

        let amb_config = &config().ambient;
        let scheduler_config = AmbientSchedulerConfig {
            min_interval_minutes: amb_config.min_interval_minutes,
            max_interval_minutes: amb_config.max_interval_minutes,
            pause_on_active_session: amb_config.pause_on_active_session,
            ..Default::default()
        };
        let mut scheduler = AdaptiveScheduler::new(scheduler_config);

        // Initialize safety system for ambient tools
        ambient_tools::init_safety_system(Arc::clone(&self.inner.safety));

        loop {
            // Check state
            let state = { self.inner.state.read().await.clone() };

            let ambient_allowed = ambient_allowed(&state.status);

            if ambient_allowed {
                // Update scheduler's user-active state
                let active_sessions = *self.inner.active_user_sessions.read().await;
                scheduler.set_user_active(active_sessions > 0);

                // Check if we should pause
                if scheduler.should_pause() {
                    let mut s = self.inner.state.write().await;
                    s.status = AmbientStatus::Paused {
                        reason: "user session active".to_string(),
                    };
                    drop(s);

                    // Sleep until nudged or 60s
                    tokio::select! {
                        _ = self.inner.wake_notify.notified() => {},
                        _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {},
                    }
                    continue;
                }

                // Drop stale permission requests whose originating session is no longer active.
                match self
                    .inner
                    .safety
                    .expire_dead_session_requests("ambient_runner_gc")
                {
                    Ok(expired) if !expired.is_empty() => {
                        logging::info(&format!(
                            "Ambient runner: expired {} stale permission request(s)",
                            expired.len()
                        ));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        logging::warn(&format!(
                            "Ambient runner: failed to expire stale permission requests: {}",
                            e
                        ));
                    }
                }
            }

            // Load manager to check should_run and update queue info
            let (should_run, next_direct_due) = match AmbientManager::new() {
                Ok(mgr) => {
                    let next_direct_due = mgr
                        .queue()
                        .items()
                        .iter()
                        .filter(|item| item.target.is_direct_delivery())
                        .map(|item| item.scheduled_for)
                        .min();
                    // Update queue info for widget
                    {
                        let mut qc = self.inner.queue_count.write().await;
                        *qc = mgr.queue().len();
                    }
                    {
                        let mut qp = self.inner.next_queue_preview.write().await;
                        *qp = mgr.queue().peek_next().map(|i| i.context.clone());
                    }
                    // Also run if there are pending email reply directives
                    (
                        ambient_allowed && (mgr.should_run() || ambient::has_pending_directives()),
                        next_direct_due,
                    )
                }
                Err(e) => {
                    logging::error(&format!("Ambient runner: failed to load manager: {}", e));
                    (false, None)
                }
            };

            if let Err(error) = self.deliver_ready_direct_items(&provider).await {
                logging::error(&format!("Scheduled delivery failed: {error:#}"));
            }

            if !should_run {
                let sleep_secs = if ambient_allowed {
                    let interval = scheduler
                        .calculate_interval(None)
                        .as_secs()
                        .max(MAX_IDLE_POLL_SECS);
                    let next_direct_secs = next_direct_due
                        .map(|next| (next - Utc::now()).num_seconds().max(0) as u64)
                        .unwrap_or(interval);
                    interval.min(next_direct_secs.max(1))
                } else {
                    next_direct_due
                        .map(|next| (next - Utc::now()).num_seconds().max(0) as u64)
                        .map(|secs| secs.clamp(1, MAX_IDLE_POLL_SECS))
                        .unwrap_or(MAX_IDLE_POLL_SECS)
                };

                logging::info(&format!(
                    "Ambient runner: not time to run, sleeping {}s",
                    sleep_secs
                ));

                tokio::select! {
                    _ = self.inner.wake_notify.notified() => {
                        logging::info("Ambient runner: nudged awake");
                    },
                    _ = tokio::time::sleep(std::time::Duration::from_secs(sleep_secs)) => {},
                }
                continue;
            }

            // Try to acquire lock
            let lock = match AmbientLock::try_acquire() {
                Ok(Some(lock)) => lock,
                Ok(None) => {
                    logging::info("Ambient runner: another instance holds the lock, waiting");
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    continue;
                }
                Err(e) => {
                    logging::error(&format!("Ambient runner: lock error: {}", e));
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    continue;
                }
            };

            // Run a cycle
            logging::info("Ambient runner: starting ambient cycle");
            self.set_running_detail("starting cycle").await;

            let cycle_result = self.run_cycle(&provider).await;

            // Clear the soft interrupt queue — cycle is done
            {
                let mut aq = self.inner.active_cycle_queue.write().await;
                *aq = None;
            }

            match cycle_result {
                Ok(result) => {
                    logging::info(&format!(
                        "Ambient cycle complete: {} memories modified, {} compactions",
                        result.memories_modified, result.compactions
                    ));

                    // Update state
                    if let Ok(mut mgr) = AmbientManager::new() {
                        let _ = mgr.record_cycle_result(result.clone());
                    }
                    let mut s = self.inner.state.write().await;
                    s.record_cycle(&result);
                    let _ = s.save();

                    scheduler.on_successful_cycle();

                    // Save transcript
                    let transcript = crate::safety::AmbientTranscript {
                        session_id: format!("ambient_{}", Utc::now().format("%Y%m%d_%H%M%S")),
                        started_at: result.started_at,
                        ended_at: Some(result.ended_at),
                        status: match result.status {
                            CycleStatus::Complete => crate::safety::TranscriptStatus::Complete,
                            CycleStatus::Interrupted => {
                                crate::safety::TranscriptStatus::Interrupted
                            }
                            CycleStatus::Incomplete => crate::safety::TranscriptStatus::Incomplete,
                        },
                        provider: provider.name().to_string(),
                        model: provider.model(),
                        actions: Vec::new(),
                        pending_permissions: self.inner.safety.pending_requests().len(),
                        summary: Some(result.summary.clone()),
                        compactions: result.compactions,
                        memories_modified: result.memories_modified,
                        conversation: result.conversation.clone(),
                    };
                    let _ = self.inner.safety.save_transcript(&transcript);

                    // Send notifications (fire-and-forget)
                    self.inner.notifier.dispatch_cycle_summary(&transcript);

                    // Stored memories are recalled directly by Jev, so ambient
                    // cycles must not initialize or backfill an embedding model.
                }
                Err(e) => {
                    logging::error(&format!("Ambient cycle failed: {}", e));
                    scheduler.on_rate_limit_hit();

                    let mut s = self.inner.state.write().await;
                    s.status = AmbientStatus::Idle;
                    let _ = s.save();
                }
            }

            // Release lock
            let _ = lock.release();

            // Calculate next sleep interval
            let interval = scheduler.calculate_interval(None);
            let sleep_secs = interval.as_secs().max(30);

            // Update state with scheduled wake
            {
                let mut s = self.inner.state.write().await;
                if matches!(
                    s.status,
                    AmbientStatus::Running { .. } | AmbientStatus::Idle
                ) {
                    s.status = AmbientStatus::Scheduled {
                        next_wake: Utc::now() + chrono::Duration::seconds(sleep_secs as i64),
                    };
                    let _ = s.save();
                }
            }

            logging::info(&format!("Ambient runner: next cycle in {}s", sleep_secs));

            tokio::select! {
                _ = self.inner.wake_notify.notified() => {
                    logging::info("Ambient runner: nudged awake after cycle");
                },
                _ = tokio::time::sleep(std::time::Duration::from_secs(sleep_secs)) => {},
            }
        }
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "runner_tests.rs"]
mod runner_tests;
