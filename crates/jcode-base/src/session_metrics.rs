//! Lock-free per-session runtime metrics.
//!
//! These metrics are tracked in a process-global registry rather than on the
//! `Agent` struct itself. That is deliberate: callers such as `swarm list`
//! read per-agent stats while the agent may be actively processing a turn and
//! holding its own `Mutex<Agent>` lock. Anything stored behind that lock is
//! unavailable (`try_lock` fails) exactly when an agent is busiest, which is
//! when churn/turn data is most interesting. Keeping these counters in a
//! separate registry lets us observe live activity without contending on the
//! agent lock.
//!
//! The registry stores a small ring of recent token-usage samples per session
//! so we can report a "tokens churned over the last N seconds" rate, plus a
//! cumulative turn counter.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an individual token sample stays in the rolling window.
const SAMPLE_WINDOW: Duration = Duration::from_secs(60);

/// Maximum samples retained per session to bound memory. At one sample per
/// provider response this comfortably covers the rolling window.
const MAX_SAMPLES: usize = 256;

/// A missing prompt prevents a total, but doesn't invalidate a reported output.
#[derive(Clone, Copy)]
struct TokenCounts {
    total: Option<u64>,
    output: Option<u64>,
}

fn checked_sum(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    a?.checked_add(b?)
}

impl TokenCounts {
    fn combine(self, next: Self) -> Self {
        Self {
            total: checked_sum(self.total, next.total),
            output: checked_sum(self.output, next.output),
        }
    }
}

struct TokenSample {
    at: Instant,
    counts: TokenCounts,
}

#[derive(Default)]
struct SessionMetrics {
    samples: Vec<TokenSample>,
    /// A window crossing an evicted sample cannot report a complete sum.
    last_eviction: Option<Instant>,
    turns: u64,
    /// `None` only before the first response. Missing counts stay missing.
    cumulative: Option<TokenCounts>,
    /// Checked, cache-inclusive prompt of the most recent provider response.
    latest_context_tokens: Option<u64>,
    /// Last observed activity of any kind: token usage, turn start, tool
    /// events, or swarm task heartbeats/checkpoints. Used to answer "is this
    /// agent actually doing something right now" independently of lifecycle
    /// status transitions, which can stay unchanged for minutes mid-turn.
    last_activity: Option<Instant>,
}

impl SessionMetrics {
    fn prune(&mut self, now: Instant) {
        let expired = self
            .samples
            .partition_point(|sample| now.duration_since(sample.at) > SAMPLE_WINDOW);
        let remove = expired.max(self.samples.len().saturating_sub(MAX_SAMPLES));
        if remove > 0 {
            self.last_eviction = Some(self.samples[remove - 1].at);
            self.samples.drain(..remove);
        }
    }

    fn recent(&self, now: Instant, lookback: Duration) -> Option<TokenCounts> {
        let in_window = |at| now.duration_since(at) <= lookback;
        if self.last_eviction.is_some_and(in_window) {
            return None;
        }
        self.samples
            .iter()
            .filter(|sample| in_window(sample.at))
            .map(|sample| sample.counts)
            .reduce(TokenCounts::combine)
    }
}

static REGISTRY: Mutex<Option<HashMap<String, SessionMetrics>>> = Mutex::new(None);

fn with_registry<R>(f: impl FnOnce(&mut HashMap<String, SessionMetrics>) -> R) -> Option<R> {
    // Metrics are advisory. A poisoned registry may contain partial updates.
    let Ok(mut guard) = REGISTRY.lock() else {
        return None;
    };
    let map = guard.get_or_insert_with(HashMap::new);
    Some(f(map))
}

/// Record every accepted response, including one without counters. A remote
/// agent's last response can update context but cannot cover its entire loop.
pub fn record_token_usage(
    session_id: &str,
    prompt_tokens: Option<u64>,
    output_tokens: Option<u64>,
    response_only: bool,
) {
    if session_id.is_empty() {
        return;
    }
    let output = output_tokens.filter(|_| !response_only);
    let counts = TokenCounts {
        total: checked_sum(prompt_tokens, output),
        output,
    };
    with_registry(|map| {
        let now = Instant::now();
        let entry = map.entry(session_id.to_string()).or_default();
        entry.samples.push(TokenSample { at: now, counts });
        entry.cumulative = Some(entry.cumulative.map_or(counts, |sum| sum.combine(counts)));
        entry.latest_context_tokens = prompt_tokens;
        entry.last_activity = Some(now);
        entry.prune(now);
    });
}

/// Record that a session completed (or started) a turn.
pub fn record_turn(session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    with_registry(|map| {
        let entry = map.entry(session_id.to_string()).or_default();
        entry.turns = entry.turns.saturating_add(1);
        entry.last_activity = Some(Instant::now());
    });
}

/// Record a generic activity mark for a session (tool start/finish, swarm
/// task heartbeat/checkpoint, throttled streaming progress). Cheap: one
/// registry lock and one `Instant` store, so it is safe to call from hot
/// paths as long as callers throttle per-token call sites.
pub fn record_activity(session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    with_registry(|map| {
        let entry = map.entry(session_id.to_string()).or_default();
        entry.last_activity = Some(Instant::now());
    });
}

/// Seconds since the session's last recorded activity, or `None` if the
/// session has never recorded any activity.
pub fn last_activity_age_secs(session_id: &str) -> Option<u64> {
    with_registry(|map| {
        map.get(session_id)
            .and_then(|entry| entry.last_activity)
            .map(|at| at.elapsed().as_secs())
    })
    .flatten()
}

/// Rewinding changes the active context, not the work the provider performed.
pub fn invalidate_context(session_id: &str) {
    with_registry(|map| {
        if let Some(entry) = map.get_mut(session_id) {
            entry.latest_context_tokens = None;
        }
    });
}

/// Latest context size and cumulative output tokens, independently known.
pub fn token_totals(session_id: &str) -> (Option<u64>, Option<u64>) {
    with_registry(|map| {
        let entry = map.get(session_id)?;
        Some((entry.latest_context_tokens, entry.cumulative?.output))
    })
    .flatten()
    .unwrap_or((None, None))
}

/// Snapshot of a session's recent activity. Counts require a nonempty window
/// and complete coverage of every response in it. Reported zeros are valid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionMetricsSnapshot {
    /// Total tokens observed within the lookback window.
    pub recent_total_tokens: Option<u64>,
    /// Output tokens observed within the lookback window.
    pub recent_output_tokens: Option<u64>,
    /// Cumulative total tokens for the session lifetime.
    pub cumulative_total_tokens: Option<u64>,
    /// Cumulative output tokens for the session lifetime.
    pub cumulative_output_tokens: Option<u64>,
    /// An accepted response is activity even when its counters are unknown.
    pub has_responses: bool,
    /// Number of turns recorded for the session.
    pub turns: u64,
    /// Seconds since the last observed activity (tokens, turns, tool events,
    /// or swarm task heartbeats). `None` when no activity was ever recorded.
    pub last_activity_age_secs: Option<u64>,
}

impl SessionMetricsSnapshot {
    pub fn has_activity(&self) -> bool {
        self.has_responses || self.turns > 0
    }
}

/// Read a snapshot of a session's metrics, summing token samples within the
/// given lookback window. Returns `None` if the session has no recorded
/// metrics.
pub fn snapshot(session_id: &str, lookback: Duration) -> Option<SessionMetricsSnapshot> {
    with_registry(|map| {
        let now = Instant::now();
        let entry = map.get_mut(session_id)?;
        entry.prune(now);
        let recent = entry.recent(now, lookback);
        Some(SessionMetricsSnapshot {
            recent_total_tokens: recent.and_then(|counts| counts.total),
            recent_output_tokens: recent.and_then(|counts| counts.output),
            cumulative_total_tokens: entry.cumulative.and_then(|counts| counts.total),
            cumulative_output_tokens: entry.cumulative.and_then(|counts| counts.output),
            has_responses: entry.cumulative.is_some(),
            turns: entry.turns,
            last_activity_age_secs: entry
                .last_activity
                .map(|at| now.saturating_duration_since(at).as_secs()),
        })
    })
    .flatten()
}

/// Remove a session's metrics, called when the session leaves the swarm or
/// disconnects, to avoid unbounded growth.
pub fn forget(session_id: &str) {
    with_registry(|map| {
        map.remove(session_id);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_snapshots_token_usage() {
        let sid = "session_metrics_test_basic";
        forget(sid);
        record_token_usage(sid, Some(60), Some(40), false);
        record_token_usage(sid, Some(30), Some(20), false);
        assert_eq!(token_totals(sid), (Some(30), Some(60)));
        let snap = snapshot(sid, Duration::from_secs(10)).expect("snapshot");
        assert_eq!(snap.recent_total_tokens, Some(150));
        assert_eq!(snap.recent_output_tokens, Some(60));
        assert_eq!(snap.cumulative_total_tokens, Some(150));
        assert_eq!(snap.cumulative_output_tokens, Some(60));
        forget(sid);
    }

    #[test]
    fn counts_turns() {
        let sid = "session_metrics_test_turns";
        forget(sid);
        record_turn(sid);
        record_turn(sid);
        record_turn(sid);
        let snap = snapshot(sid, Duration::from_secs(10)).expect("snapshot");
        assert_eq!(snap.turns, 3);
        assert_eq!(token_totals(sid), (None, None));
        assert_eq!(snap.recent_total_tokens, None);
        assert_eq!(snap.recent_output_tokens, None);
        assert_eq!(snap.cumulative_total_tokens, None);
        assert_eq!(snap.cumulative_output_tokens, None);
        forget(sid);
    }

    #[test]
    fn ignores_empty_id_but_retains_explicit_zero() {
        let sid = "session_metrics_test_zero";
        forget(sid);
        record_token_usage("", Some(60), Some(40), false);
        assert!(snapshot("", SAMPLE_WINDOW).is_none());
        record_token_usage(sid, Some(0), Some(0), false);
        assert_eq!(token_totals(sid), (Some(0), Some(0)));
        let snap = snapshot(sid, SAMPLE_WINDOW).unwrap();
        assert_eq!(snap.recent_total_tokens, Some(0));
        assert_eq!(snap.recent_output_tokens, Some(0));
        assert_eq!(snap.cumulative_total_tokens, Some(0));
        assert_eq!(snap.cumulative_output_tokens, Some(0));
        forget(sid);
    }

    #[test]
    fn output_only_clears_stale_context_but_preserves_output_coverage() {
        let sid = "session_metrics_test_output_only";
        forget(sid);
        record_token_usage(sid, Some(100), Some(40), false);
        record_token_usage(sid, None, Some(2), false);
        assert_eq!(token_totals(sid), (None, Some(42)));
        let snap = snapshot(sid, SAMPLE_WINDOW).unwrap();
        assert_eq!(snap.recent_total_tokens, None);
        assert_eq!(snap.cumulative_total_tokens, None);
        assert_eq!(snap.recent_output_tokens, Some(42));
        assert_eq!(snap.cumulative_output_tokens, Some(42));
        forget(sid);
    }

    #[test]
    fn silent_missing_output_and_response_only_break_coverage_not_latest_prompt() {
        let sid = "session_metrics_test_incomplete";
        for (prompt, output, response_only) in [
            (None, None, false),
            (Some(42), None, false),
            (Some(42), Some(7), true),
            (None, Some(7), true),
        ] {
            forget(sid);
            record_token_usage(sid, Some(100), Some(20), false);
            record_token_usage(sid, prompt, output, response_only);
            assert_eq!(token_totals(sid), (prompt, None));
            record_token_usage(sid, Some(10), Some(5), false);
            assert_eq!(token_totals(sid), (Some(10), None));
            let snap = snapshot(sid, SAMPLE_WINDOW).unwrap();
            assert!(snap.has_activity());
            assert_eq!(snap.recent_total_tokens, None);
            assert_eq!(snap.recent_output_tokens, None);
            assert_eq!(snap.cumulative_total_tokens, None);
            assert_eq!(snap.cumulative_output_tokens, None);
        }
        forget(sid);
    }

    #[test]
    fn recent_window_recovers_after_an_incomplete_response_ages_out() {
        let sid = "session_metrics_test_window";
        forget(sid);
        record_token_usage(sid, None, None, false);
        with_registry(|map| {
            map.get_mut(sid).unwrap().samples[0].at -= Duration::from_secs(20);
        });
        record_token_usage(sid, Some(10), Some(5), false);
        let snap = snapshot(sid, Duration::from_secs(10)).unwrap();
        assert_eq!(snap.recent_total_tokens, Some(15));
        assert_eq!(snap.recent_output_tokens, Some(5));
        assert_eq!(snap.cumulative_total_tokens, None);
        assert_eq!(snap.cumulative_output_tokens, None);
        forget(sid);
    }

    #[test]
    fn truncated_window_does_not_publish_a_subtotal() {
        let sid = "session_metrics_test_eviction";
        forget(sid);
        for _ in 0..=MAX_SAMPLES {
            record_token_usage(sid, Some(1), Some(1), false);
        }
        let snap = snapshot(sid, SAMPLE_WINDOW).unwrap();
        assert_eq!(snap.recent_total_tokens, None);
        assert_eq!(snap.recent_output_tokens, None);
        assert_eq!(
            snap.cumulative_total_tokens,
            Some(2 * (MAX_SAMPLES as u64 + 1))
        );
        assert_eq!(snap.cumulative_output_tokens, Some(MAX_SAMPLES as u64 + 1));
        forget(sid);
    }

    #[test]
    fn overflow_invalidates_only_the_affected_counts() {
        let sid = "session_metrics_test_overflow";
        forget(sid);
        record_token_usage(sid, Some(u64::MAX), Some(1), false);
        let snap = snapshot(sid, SAMPLE_WINDOW).unwrap();
        assert_eq!(snap.recent_total_tokens, None);
        assert_eq!(snap.cumulative_total_tokens, None);
        assert_eq!(snap.cumulative_output_tokens, Some(1));
        record_token_usage(sid, Some(0), Some(u64::MAX), false);
        let snap = snapshot(sid, SAMPLE_WINDOW).unwrap();
        assert_eq!(snap.recent_output_tokens, None);
        assert_eq!(snap.cumulative_output_tokens, None);
        assert_eq!(token_totals(sid), (Some(0), None));
        forget(sid);
    }

    #[test]
    fn forget_clears_state() {
        let sid = "session_metrics_test_forget";
        forget(sid);
        record_turn(sid);
        assert!(snapshot(sid, Duration::from_secs(10)).is_some());
        forget(sid);
        assert!(snapshot(sid, Duration::from_secs(10)).is_none());
    }

    #[test]
    fn records_last_activity_age() {
        let sid = "session_metrics_test_activity";
        forget(sid);
        assert_eq!(last_activity_age_secs(sid), None);
        record_activity(sid);
        let age = last_activity_age_secs(sid).expect("activity age");
        assert!(age <= 1, "fresh activity should be ~0s old, got {age}");
        let snap = snapshot(sid, Duration::from_secs(10)).expect("snapshot");
        assert!(snap.last_activity_age_secs.is_some());
        forget(sid);
        assert_eq!(last_activity_age_secs(sid), None);
    }

    #[test]
    fn token_usage_and_turns_mark_activity() {
        let sid = "session_metrics_test_activity_sources";
        forget(sid);
        record_token_usage(sid, Some(5), Some(5), false);
        assert!(last_activity_age_secs(sid).is_some());
        forget(sid);
        record_turn(sid);
        assert!(last_activity_age_secs(sid).is_some());
        forget(sid);
    }

    #[test]
    fn record_activity_ignores_empty_session() {
        record_activity("");
        assert_eq!(last_activity_age_secs(""), None);
    }
}
