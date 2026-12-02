// Purpose: Track the synchronous-wait to think/edit time ratio and surface a warning row.
use std::time::{Duration, Instant};

use crate::tui::ProcessingStatus;

/// Minimum combined (sync_wait + think_edit) duration before surfacing a warning.
const MIN_TOTAL_DURATION: Duration = Duration::from_secs(30);
/// Minimum synchronous wait duration before surfacing a warning.
const MIN_SYNC_WAIT_DURATION: Duration = Duration::from_secs(20);
/// Ratio threshold (`sync_wait / (sync_wait + think_edit)`) for a warning.
const WARN_RATIO_THRESHOLD: f64 = 0.60;
/// Ratio threshold for a high-severity warning.
const HIGH_RATIO_THRESHOLD: f64 = 0.80;
/// Cap per-tick delta so OS sleep/suspend does not attribute hours to one state.
const MAX_TICK_DELTA: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Warning,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncWaitRow {
    pub label: String,
    pub detail: String,
    pub severity: Severity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivityBucket {
    SyncWait,
    ThinkEdit,
    Other,
}

fn classify_tool(name: &str) -> ActivityBucket {
    let base = name
        .trim()
        .split(|c: char| c.is_whitespace() || c == ':' || c == '(')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match base.as_str() {
        "edit" | "multiedit" | "write" | "apply_patch" | "patch" | "replace" => {
            ActivityBucket::ThinkEdit
        }
        "bg" | "swarm" | "bash" | "selfdev" | "wait" | "sleep" => ActivityBucket::SyncWait,
        _ => ActivityBucket::Other,
    }
}

fn classify_status(status: &ProcessingStatus) -> ActivityBucket {
    match status {
        ProcessingStatus::Thinking(_) | ProcessingStatus::Streaming => ActivityBucket::ThinkEdit,
        ProcessingStatus::RunningTool(name) => classify_tool(name),
        ProcessingStatus::Idle
        | ProcessingStatus::Sending
        | ProcessingStatus::Connecting(_)
        | ProcessingStatus::WaitingForNetwork { .. } => ActivityBucket::Other,
    }
}

fn format_compact_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem}s")
        }
    }
}

#[derive(Debug, Default)]
pub struct Tracker {
    sync_wait: Duration,
    think_edit: Duration,
    last_sample: Option<(Instant, ActivityBucket)>,
    cached_row: Option<SyncWaitRow>,
}

impl Tracker {
    pub fn reset(&mut self) {
        self.sync_wait = Duration::ZERO;
        self.think_edit = Duration::ZERO;
        self.last_sample = None;
        self.cached_row = None;
    }

    /// Sample the current processing status at `now`. Returns `true` when the
    /// rendered warning row changed and the TUI should redraw.
    pub fn sample_at(&mut self, status: &ProcessingStatus, now: Instant) -> bool {
        let bucket = classify_status(status);
        if let Some((prev_at, prev_bucket)) = self.last_sample {
            let delta = now.saturating_duration_since(prev_at).min(MAX_TICK_DELTA);
            match prev_bucket {
                ActivityBucket::SyncWait => self.sync_wait += delta,
                ActivityBucket::ThinkEdit => self.think_edit += delta,
                ActivityBucket::Other => {}
            }
        }
        self.last_sample = if matches!(status, ProcessingStatus::Idle) {
            None
        } else {
            Some((now, bucket))
        };

        let next_row = self.compute_row();
        if next_row != self.cached_row {
            self.cached_row = next_row;
            true
        } else {
            false
        }
    }

    pub fn sample(&mut self, status: &ProcessingStatus) -> bool {
        self.sample_at(status, Instant::now())
    }

    pub fn row(&self) -> Option<&SyncWaitRow> {
        self.cached_row.as_ref()
    }

    fn compute_row(&self) -> Option<SyncWaitRow> {
        let total = self.sync_wait + self.think_edit;
        if total < MIN_TOTAL_DURATION || self.sync_wait < MIN_SYNC_WAIT_DURATION {
            return None;
        }
        let ratio = self.sync_wait.as_secs_f64() / total.as_secs_f64();
        if ratio < WARN_RATIO_THRESHOLD {
            return None;
        }
        let pct = (ratio * 100.0).round() as u64;
        let severity = if ratio >= HIGH_RATIO_THRESHOLD {
            Severity::High
        } else {
            Severity::Warning
        };
        let label = format!("⚠ sync wait {pct}%");
        let detail = format!(
            " ({} wait / {} think+edit)",
            format_compact_duration(self.sync_wait),
            format_compact_duration(self.think_edit),
        );
        Some(SyncWaitRow {
            label,
            detail,
            severity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advance(tracker: &mut Tracker, status: &ProcessingStatus, start: &mut Instant, secs: u64) {
        // Step in 1s increments so MAX_TICK_DELTA does not clamp.
        tracker.sample_at(status, *start);
        for _ in 0..secs {
            *start += Duration::from_secs(1);
            tracker.sample_at(status, *start);
        }
    }

    #[test]
    fn stays_hidden_below_minimum_window_or_ratio() {
        let mut tracker = Tracker::default();
        let mut t = Instant::now();

        // 15s sync wait, 15s thinking -> 50% (below 60% and below 20s wait)
        advance(
            &mut tracker,
            &ProcessingStatus::RunningTool("bg".into()),
            &mut t,
            15,
        );
        advance(&mut tracker, &ProcessingStatus::Thinking(t), &mut t, 15);
        assert!(tracker.row().is_none());
    }

    #[test]
    fn warns_when_sync_wait_ratio_is_high_and_clears_when_improved() {
        let mut tracker = Tracker::default();
        let mut t = Instant::now();

        // 24s sync wait, 10s thinking -> 71% -> Warning
        advance(
            &mut tracker,
            &ProcessingStatus::RunningTool("bash".into()),
            &mut t,
            24,
        );
        advance(&mut tracker, &ProcessingStatus::Thinking(t), &mut t, 10);
        let row = tracker.row().expect("expected warning row");
        assert_eq!(row.severity, Severity::Warning);
        assert!(row.label.contains("71%"), "label={}", row.label);

        // Add 30s more editing -> 24 / 64 = 37.5% -> clears
        advance(
            &mut tracker,
            &ProcessingStatus::RunningTool("edit".into()),
            &mut t,
            30,
        );
        assert!(tracker.row().is_none());
    }

    #[test]
    fn escalates_to_high_severity_above_80_percent() {
        let mut tracker = Tracker::default();
        let mut t = Instant::now();

        advance(
            &mut tracker,
            &ProcessingStatus::RunningTool("swarm".into()),
            &mut t,
            45,
        );
        advance(&mut tracker, &ProcessingStatus::Streaming, &mut t, 5);
        let row = tracker.row().expect("expected high severity row");
        assert_eq!(row.severity, Severity::High);
        assert!(row.label.contains("90%"), "label={}", row.label);
    }

    #[test]
    fn idle_time_does_not_count_as_sync_wait() {
        let mut tracker = Tracker::default();
        let mut t = Instant::now();

        advance(&mut tracker, &ProcessingStatus::Idle, &mut t, 120);
        assert!(tracker.row().is_none());
    }
}
