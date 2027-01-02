//! Automatic memory optimization turns.
//!
//! When the session is idle (or only background tasks run) and the feature is
//! enabled, queue one synthetic user turn that runs the memory optimization
//! prompt through the normal session loop with real memory tool access.

use super::*;

/// Session-local bookkeeping so the poll can stay cheap between ticks.
#[derive(Debug, Default)]
pub(super) struct MemoryOptimizeRuntime {
    pub(super) last_poll: Option<Instant>,
    /// In-memory copy of `MemoryOptimizeState::last_run_at` when the persisted
    /// stamp could not be saved (read-only home). Kept so the next poll still
    /// sees the attempt and the cooldown holds within this process.
    pub(super) last_attempt: Option<chrono::DateTime<chrono::Utc>>,
    /// Set when this session queued an optimize pass and owns the process-
    /// global undo journal (`crate::memory::arm`). The pass mutates the real
    /// store through ordinary tool calls, so a mid-pass model failure must
    /// roll the journal back to keep the promise that a failed pass leaves
    /// the store unchanged. Only the local run loop can roll back, so remote
    /// passes never arm it.
    pub(super) armed: bool,
}

/// Common guards + trigger decision for automatic passes. Returns true when a
/// pass should fire. `now` drives the idle clock, `utc` the persisted
/// cooldown. The once-per-minute poll throttle lives in the callers, so it can
/// gate (and stamp) before this check runs.
///
/// The cooldown state is a plain file without locking: two concurrent sessions
/// can both pass the cooldown check inside one tick and queue one pass each.
/// `min_interval_secs` bounds the damage to a single duplicate per window, so
/// the race is accepted rather than paying for cross-process locking.
fn memory_optimize_should_fire(
    app: &App,
    cfg: &crate::config::MemoryOptimizeConfig,
    now: Instant,
    utc: chrono::DateTime<chrono::Utc>,
) -> bool {
    // SSH remotes run tools on the host, but the turn queue the poll feeds
    // only works for the local run loop and the daemon-attached tick loop.
    // SSH clients historically never polled here; keep that behavior.
    if crate::tui::is_ssh_remote() {
        return false;
    }
    if app.is_replay {
        return false;
    }
    if app.is_processing() || app.pending_turn || app.pending_queued_dispatch {
        return false;
    }
    if !app.memory_enabled {
        return false;
    }
    // Do not race queued work: same guard the queued-command dispatcher uses.
    if !app.queued_messages.is_empty() || !app.queued_commands.is_empty() {
        return false;
    }
    let bg_running = app
        .background_task_rows
        .iter()
        .any(|task| task.status == crate::tui::BackgroundTaskRowStatus::Running);
    let last_activity = [
        app.last_user_interaction,
        app.last_stream_activity,
        Some(app.app_started),
    ]
    .into_iter()
    .flatten()
    .max();
    let idle_secs = last_activity.map_or(0, |last| now.duration_since(last).as_secs());
    let mut state = crate::memory_optimize::MemoryOptimizeState::load();
    // A stamp that failed to persist still counts inside this process. When a
    // stale persisted timestamp also exists, the newer of the two wins: an old
    // on-disk `last_run_at` must not let the next poll queue another pass
    // right after a failed save (greptile 4817995229 residual).
    if let Some(attempt) = app.memory_optimize.last_attempt
        && !state
            .last_run_at
            .is_some_and(|persisted: chrono::DateTime<chrono::Utc>| persisted >= attempt)
    {
        state.last_run_at = Some(attempt);
    }
    crate::memory_optimize::should_auto_run(cfg, &state, idle_secs, bg_running, utc)
}

impl App {
    pub(super) fn poll_memory_optimize(&mut self) {
        self.poll_memory_optimize_with(Instant::now(), chrono::Utc::now(), true);
    }

    /// Shared core of the automatic-pass poll. `throttle` gates (and stamps)
    /// the once-per-minute limit with the same semantics for production and
    /// tests: a rejection inside the window never moves the stamp, so every
    /// tick cannot restart the wait.
    fn poll_memory_optimize_with(
        &mut self,
        now: Instant,
        utc: chrono::DateTime<chrono::Utc>,
        throttle: bool,
    ) -> bool {
        let mut cfg = crate::config::config().memory_optimize.clone();
        cfg.enabled = super::commands::memory_optimize_effective_enabled(self);
        if !cfg.enabled {
            return false;
        }
        if throttle {
            let throttled = self
                .memory_optimize
                .last_poll
                .is_some_and(|last| now.duration_since(last) < Duration::from_secs(60));
            if throttled {
                return false;
            }
            self.memory_optimize.last_poll = Some(now);
        }
        if !memory_optimize_should_fire(self, &cfg, now, utc) {
            return false;
        }
        // A draft with attachments must not be displaced: staging the
        // maintenance turn consumes or drops the pending image payloads.
        // Skip this poll; the cooldown stamp has not moved, so the pass
        // runs on a later poll once the draft is sent or cleared.
        // (Greptile 4835853564)
        if !self.pending_images.is_empty() {
            return false;
        }
        // Cooldown stamp first: a failed save still counts as attempted, so a
        // read-only home cannot loop-queue passes every tick. Retain the
        // attempt in memory too, so a persistently failing save does not
        // re-queue a pass every poll once the same process loaded the state.
        let stamped = crate::memory_optimize::mark_started(utc);
        if stamped.save().is_err() {
            self.memory_optimize.last_attempt = Some(utc);
        }
        super::commands::queue_memory_optimize_turn(
            self,
            "Memory optimize: queued automatic pass.".to_string(),
            "Session is idle: running automatic memory optimization.".to_string(),
        );
        true
    }

    /// Test hook: same shared core as `poll_memory_optimize` with injected
    /// clocks. `throttle: false` skips the once-per-minute poll limit so tests
    /// can drive the trigger decision directly; pass `true` to exercise it.
    #[cfg(test)]
    pub(super) fn poll_memory_optimize_at(
        &mut self,
        now: Instant,
        utc: chrono::DateTime<chrono::Utc>,
        throttle: bool,
    ) -> bool {
        self.poll_memory_optimize_with(now, utc, throttle)
    }
}

#[cfg(test)]
mod tests {
    // Tests live in tests/memory_optimize.rs, included from tests.rs so they
    // can reuse the shared `create_test_app`/`with_temp_jcode_home` fixtures.
}
