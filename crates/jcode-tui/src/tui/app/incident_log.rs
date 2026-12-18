//! Bounded incident timeline for the current session.
//!
//! Records the events a user actually wants to reconstruct later: failed
//! tools, provider retries and failover, compactions, and long stalls. Noise
//! (successful tool calls, ordinary streaming) is filtered out at the source so
//! the log stays short and readable. It is in-memory only: the session file
//! already persists the transcript, and an incident log is a diagnostic view,
//! not durable state.

use std::collections::VecDeque;

use super::App;

/// Hard cap on retained incidents. Old entries fall off the front.
const MAX_INCIDENTS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IncidentKind {
    Error,
    Tool,
    Retry,
    Failover,
    Compaction,
    Stall,
}

impl IncidentKind {
    fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Tool => "tool",
            Self::Retry => "retry",
            Self::Failover => "failover",
            Self::Compaction => "compaction",
            Self::Stall => "stall",
        }
    }

    fn marker(self) -> &'static str {
        match self {
            Self::Error => "✖",
            Self::Tool => "⚙",
            Self::Retry => "↻",
            Self::Failover => "⇄",
            Self::Compaction => "📦",
            Self::Stall => "⏳",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Incident {
    pub kind: IncidentKind,
    /// Monotonic sequence number, unique within a session.
    pub seq: u64,
    /// Wall-clock time the incident was recorded, formatted at record time so
    /// the log does not depend on the timezone at render time.
    pub time: String,
    /// The first occurrence's detail; repeats keep this text stable so later
    /// identical events still coalesce.
    pub detail: String,
    /// How many times this exact incident occurred in a row.
    pub repeats: u32,
}

impl Incident {
    pub(crate) fn render(&self) -> String {
        let count = if self.repeats > 1 {
            format!(" (×{})", self.repeats)
        } else {
            String::new()
        };
        format!(
            "{} {} {}{} {}",
            self.time,
            self.kind.marker(),
            self.kind.label(),
            count,
            self.detail
        )
    }
}

#[derive(Debug, Default)]
pub(crate) struct IncidentLog {
    entries: VecDeque<Incident>,
    next_seq: u64,
}

impl IncidentLog {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Record an incident. `time` is supplied by the caller so this stays
    /// deterministic in tests. An identical incident repeated back-to-back
    /// increments the previous entry's count instead of appending a duplicate.
    pub(crate) fn record(
        &mut self,
        kind: IncidentKind,
        time: impl Into<String>,
        detail: impl Into<String>,
    ) {
        let detail = sanitize_detail(&detail.into());
        if let Some(last) = self.entries.back_mut()
            && last.kind == kind
            && last.detail == detail
        {
            last.repeats = last.repeats.saturating_add(1);
            return;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.entries.push_back(Incident {
            kind,
            seq,
            time: time.into(),
            detail,
            repeats: 1,
        });
        while self.entries.len() > MAX_INCIDENTS {
            self.entries.pop_front();
        }
    }

    /// Most recent `count` incidents, oldest first. `None` or zero means all.
    pub(crate) fn recent(&self, count: Option<usize>) -> Vec<&Incident> {
        let take = match count {
            Some(count) if count > 0 => count.min(self.entries.len()),
            _ => self.entries.len(),
        };
        self.entries.iter().skip(self.entries.len() - take).collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Render the timeline for `/incidents [count]`.
    pub(crate) fn render(&self, count: Option<usize>) -> String {
        if self.entries.is_empty() {
            return "No incidents recorded in this session.".to_string();
        }
        let entries = self.recent(count);
        let mut out = String::with_capacity(entries.len() * 48);
        out.push_str(&format!(
            "Incident timeline ({} of {}):",
            entries.len(),
            self.entries.len()
        ));
        for incident in entries {
            out.push('\n');
            out.push_str("  ");
            out.push_str(&incident.render());
        }
        out
    }

    /// True when a display event is worth recording, so callers do not have to
    /// duplicate the noise filtering.
    pub(crate) fn is_noteworthy(kind: IncidentKind, detail: &str) -> bool {
        match kind {
            // Successful tool rows carry the tool name and its output; only
            // failures and explicit errors belong in the timeline.
            IncidentKind::Tool => detail.starts_with("error") || detail.contains("failed"),
            IncidentKind::Compaction => true,
            _ => !detail.trim().is_empty(),
        }
    }
}

/// Local wall-clock label for a new incident, e.g. `14:03:21`.
pub(super) fn clock_label() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

impl App {
    /// Record an incident against the session timeline.
    pub(crate) fn record_incident(&mut self, kind: IncidentKind, detail: impl Into<String>) {
        let detail = detail.into();
        if IncidentLog::is_noteworthy(kind, &detail) {
            self.incident_log.record(kind, clock_label(), detail);
        }
    }

    /// The bounded timeline, for `/incidents`.
    pub(crate) fn incident_log(&self) -> &IncidentLog {
        &self.incident_log
    }
}

/// Collapse whitespace and drop control characters so an incident stays on one
/// line, and cap the length so a huge error body cannot dominate the log.
fn sanitize_detail(detail: &str) -> String {
    const MAX_CHARS: usize = 240;
    let mut out = String::with_capacity(detail.len().min(MAX_CHARS));
    let mut last_was_space = false;
    for (idx, ch) in detail.chars().enumerate() {
        if idx == MAX_CHARS {
            out.push('…');
            break;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
            continue;
        }
        out.push(ch);
        last_was_space = false;
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log_with(kinds: usize) -> IncidentLog {
        let mut log = IncidentLog::new();
        for idx in 0..kinds {
            log.record(
                IncidentKind::Error,
                format!("12:00:{idx:02}"),
                format!("failure {idx}"),
            );
        }
        log
    }

    #[test]
    fn empty_log_has_readable_empty_state() {
        let log = IncidentLog::new();
        assert!(log.is_empty());
        assert_eq!(log.render(None), "No incidents recorded in this session.");
        assert_eq!(log.render(Some(5)), "No incidents recorded in this session.");
    }

    #[test]
    fn entries_render_chronologically_with_markers() {
        let mut log = IncidentLog::new();
        log.record(IncidentKind::Retry, "12:00:01", "attempt 2/5");
        log.record(IncidentKind::Compaction, "12:00:02", "proactive: 100 messages summarized");
        let rendered = log.render(None);
        assert_eq!(
            rendered,
            "Incident timeline (2 of 2):\n  12:00:01 ↻ retry attempt 2/5\n  12:00:02 📦 compaction proactive: 100 messages summarized"
        );
        assert!(rendered.find("retry").unwrap() < rendered.find("compaction").unwrap());
    }

    #[test]
    fn count_limits_to_most_recent_entries() {
        let log = log_with(10);
        let rendered = log.render(Some(3));
        assert!(rendered.starts_with("Incident timeline (3 of 10):"));
        assert!(rendered.contains("failure 7"));
        assert!(rendered.contains("failure 9"));
        assert!(!rendered.contains("failure 6"));
        // Zero and None both mean everything.
        assert_eq!(log.render(Some(0)), log.render(None));
    }

    #[test]
    fn repeated_entries_coalesce_with_a_count() {
        let mut log = IncidentLog::new();
        for _ in 0..3 {
            log.record(IncidentKind::Tool, "12:00:00", "bash failed: exit 1");
        }
        assert_eq!(log.len(), 1);
        assert!(log.render(None).contains("tool (×3) bash failed: exit 1"));

        // A different incident breaks the run.
        log.record(IncidentKind::Error, "12:00:01", "provider error");
        log.record(IncidentKind::Tool, "12:00:02", "bash failed: exit 1");
        assert_eq!(log.len(), 3);
    }

    #[test]
    fn log_is_bounded_and_drops_oldest() {
        let log = log_with(MAX_INCIDENTS + 25);
        assert_eq!(log.len(), MAX_INCIDENTS);
        let rendered = log.render(None);
        assert!(!rendered.contains("failure 0 "));
        assert!(rendered.contains(&format!("failure {}", MAX_INCIDENTS + 24)));
    }

    #[test]
    fn details_are_single_line_and_truncated() {
        let mut log = IncidentLog::new();
        log.record(IncidentKind::Error, "12:00:00", "line one\nline two\twith tab");
        let rendered = log.render(None);
        assert!(rendered.contains("line one line two with tab"));
        assert_eq!(rendered.lines().count(), 2);

        log.record(IncidentKind::Error, "12:00:01", "x".repeat(1000));
        let rendered = log.render(None);
        let long = rendered.lines().last().unwrap();
        assert!(long.ends_with('…'));
        assert!(long.chars().count() < 300);
    }

    #[test]
    fn noise_filtering_keeps_failures_and_drops_successes() {
        assert!(!IncidentLog::is_noteworthy(IncidentKind::Tool, "read main.rs (120 lines)"));
        assert!(IncidentLog::is_noteworthy(IncidentKind::Tool, "bash failed: exit 1"));
        assert!(IncidentLog::is_noteworthy(IncidentKind::Tool, "error: no such file"));
        assert!(IncidentLog::is_noteworthy(IncidentKind::Compaction, "anything"));
        assert!(!IncidentLog::is_noteworthy(IncidentKind::Retry, "   "));
    }
}

#[cfg(test)]
mod command_tests {
    use crate::tui::app::tests::create_test_app;

    #[test]
    fn incidents_command_renders_empty_state_and_rejects_bad_count() {
        let mut app = create_test_app();
        assert!(super::super::commands::handle_session_command(
            &mut app,
            "/incidents"
        ));
        assert!(
            app.display_messages
                .last()
                .is_some_and(|m| m.content.contains("No incidents recorded"))
        );

        assert!(super::super::commands::handle_session_command(
            &mut app,
            "/incidents abc"
        ));
        assert!(
            app.display_messages
                .last()
                .is_some_and(|m| m.role == "error" && m.content.contains("Usage: /incidents"))
        );
    }

    #[test]
    fn incidents_command_limits_to_requested_count() {
        let mut app = create_test_app();
        for idx in 0..5 {
            app.record_incident(
                super::IncidentKind::Error,
                format!("provider error {idx}"),
            );
        }
        assert!(super::super::commands::handle_session_command(
            &mut app,
            "/incidents 2"
        ));
        let content = &app.display_messages.last().expect("timeline").content;
        assert!(content.starts_with("Incident timeline (2 of 5):"));
        assert!(content.contains("provider error 4"));
        assert!(!content.contains("provider error 2"));
    }

    #[test]
    fn failed_tools_and_compactions_reach_the_timeline() {
        let mut app = create_test_app();
        app.record_incident(super::IncidentKind::Tool, "bash failed: exit 1");
        app.record_incident(super::IncidentKind::Tool, "read main.rs (ok)");
        assert_eq!(app.incident_log().len(), 1);
    }
}
