//! Model-facing sync-wait signal: how much recent working time the agent spent
//! blocked on tools (foreground bash, `bg wait`, swarm awaits, builds) instead
//! of thinking and editing. Thresholds match the TUI's sync-wait row so the
//! model is told exactly when the user sees the warning.

use serde::{Deserialize, Serialize};

const MIN_TOTAL_MS: u64 = 30_000;
const MIN_SYNC_WAIT_MS: u64 = 20_000;
const WARN_PERCENT: u64 = 60;

/// Tools whose run time is the agent waiting rather than working.
pub fn is_sync_wait_tool(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "bg" | "swarm" | "bash" | "selfdev" | "wait" | "sleep"
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncWaitSample {
    /// Time spent inside sync-wait tools.
    pub sync_ms: u64,
    /// Total active working time in the same window, including `sync_ms`.
    pub active_ms: u64,
}

impl SyncWaitSample {
    pub fn percent(&self) -> Option<u64> {
        if self.active_ms < MIN_TOTAL_MS || self.sync_ms < MIN_SYNC_WAIT_MS {
            return None;
        }
        let sync = self.sync_ms.min(self.active_ms);
        Some((sync * 100 + self.active_ms / 2) / self.active_ms)
    }

    pub fn is_high(&self) -> bool {
        self.percent().is_some_and(|pct| pct >= WARN_PERCENT)
    }
}

fn minutes(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m", (secs + 30) / 60)
    }
}

/// Note for the model when the sync-wait ratio is high. `imbalanced` adds
/// the link to a lane bottleneck flagged in the same message.
pub fn sync_wait_nudge(sample: &SyncWaitSample, imbalanced: bool) -> Option<String> {
    if !sample.is_high() {
        return None;
    }
    let pct = sample.percent()?;
    let mut note = format!(
        "Sync wait: {pct}% of recent working time ({} of {}) went to waiting on tools. \
Look for what you can optimize around those waits: start independent work in the same turn \
while a build or test runs, batch independent checks, and hand separable work to workers \
instead of waiting on each result in turn.",
        minutes(sample.sync_ms),
        minutes(sample.active_ms),
    );
    if imbalanced {
        note.push_str(
            " The lane bottleneck above is a likely cause: one lane forces one wait after another.",
        );
    }
    Some(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_or_balanced_windows_are_quiet() {
        let s = SyncWaitSample {
            sync_ms: 15_000,
            active_ms: 20_000,
        };
        assert!(sync_wait_nudge(&s, false).is_none());
        let s = SyncWaitSample {
            sync_ms: 30_000,
            active_ms: 100_000,
        };
        assert!(sync_wait_nudge(&s, true).is_none());
    }

    #[test]
    fn high_ratio_produces_note_and_links_imbalance() {
        let s = SyncWaitSample {
            sync_ms: 480_000,
            active_ms: 600_000,
        };
        assert_eq!(s.percent(), Some(80));
        let note = sync_wait_nudge(&s, true).unwrap();
        assert!(note.starts_with("Sync wait: 80% of recent working time (8m of 10m)"));
        assert!(note.contains("lane bottleneck"));
        assert!(
            !sync_wait_nudge(&s, false)
                .unwrap()
                .contains("lane bottleneck")
        );
    }

    #[test]
    fn classifies_wait_tools() {
        assert!(is_sync_wait_tool("bg"));
        assert!(is_sync_wait_tool("Bash"));
        assert!(!is_sync_wait_tool("edit"));
    }
}
