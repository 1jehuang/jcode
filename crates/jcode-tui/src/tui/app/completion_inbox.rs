//! Bounded completion inbox for background tasks and swarm workers.
//!
//! Background work finishes while the user is looking elsewhere. The inbox
//! keeps a short, newest-last record of those completions with an unread flag
//! and a next-action hint, so `/inbox` can answer "what finished, and what
//! should I do about it" without re-reading the transcript. In-memory only:
//! the transcript and session file remain the durable record.

use std::collections::VecDeque;

use super::App;
/// Hard cap. Oldest read entries are evicted first so unread work is never
/// silently dropped while the inbox is full of already-seen items.
const MAX_ENTRIES: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InboxKind {
    BackgroundTask,
    SwarmWorker,
}

impl InboxKind {
    fn label(self) -> &'static str {
        match self {
            Self::BackgroundTask => "background",
            Self::SwarmWorker => "worker",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct InboxEntry {
    /// Monotonic id within the session, rendered as `#N`.
    pub id: u64,
    pub kind: InboxKind,
    /// Display time, formatted when recorded.
    pub time: String,
    /// Short human title, e.g. the task label or worker name.
    pub title: String,
    /// One-line outcome, e.g. `completed in 42s (exit 0)`.
    pub summary: String,
    /// Longer detail shown by `/inbox open`.
    pub details: Vec<String>,
    /// What the user can do next.
    pub next_action: Option<String>,
    /// Source identifier (task id or swarm session id).
    pub source_id: String,
    pub unread: bool,
}

impl InboxEntry {
    pub(crate) fn render_line(&self) -> String {
        format!(
            "{} #{:<3} {} {} · {}",
            if self.unread { "●" } else { " " },
            self.id,
            self.time,
            self.kind.label(),
            self.title
        )
    }

    pub(crate) fn render_detail(&self) -> String {
        let mut out = format!(
            "#{} {} · {} · {}\n  {}",
            self.id,
            self.kind.label(),
            self.title,
            self.time,
            self.summary
        );
        for line in &self.details {
            out.push_str("\n  ");
            out.push_str(line);
        }
        if let Some(next) = &self.next_action {
            out.push_str("\n  → ");
            out.push_str(next);
        }
        out.push_str("\n  source: ");
        out.push_str(&self.source_id);
        out
    }
}

#[derive(Debug, Default)]
pub(crate) struct CompletionInbox {
    entries: VecDeque<InboxEntry>,
    next_id: u64,
}

impl CompletionInbox {
    pub(crate) fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            // Entries are addressed as `#N` from the UI, so ids start at 1.
            next_id: 1,
        }
    }

    /// Record a completion. Identical source ids refresh the existing entry
    /// (a task that stalls then completes) instead of duplicating it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &mut self,
        kind: InboxKind,
        time: impl Into<String>,
        title: impl Into<String>,
        summary: impl Into<String>,
        details: Vec<String>,
        next_action: Option<String>,
        source_id: impl Into<String>,
    ) {
        let source_id = source_id.into();
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.kind == kind && entry.source_id == source_id)
        {
            existing.time = time.into();
            existing.summary = summary.into();
            existing.details = details;
            if next_action.is_some() {
                existing.next_action = next_action;
            }
            existing.unread = true;
            return;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.entries.push_back(InboxEntry {
            id,
            kind,
            time: time.into(),
            title: title.into(),
            summary: summary.into(),
            details,
            next_action,
            source_id,
            unread: true,
        });
        self.trim();
    }

    /// Evict oldest read entries while over the cap; if every entry is unread,
    /// evict the oldest overall.
    fn trim(&mut self) {
        while self.entries.len() > MAX_ENTRIES {
            match self.entries.iter().position(|entry| !entry.unread) {
                Some(idx) => {
                    self.entries.remove(idx);
                }
                None => {
                    self.entries.pop_front();
                }
            }
        }
    }

    pub(crate) fn entries(&self) -> impl DoubleEndedIterator<Item = &InboxEntry> {
        self.entries.iter()
    }

    pub(crate) fn get(&self, id: u64) -> Option<&InboxEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn unread_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.unread).count()
    }

    /// Mark one entry read. Returns false when the id is unknown.
    pub(crate) fn mark_read(&mut self, id: u64) -> bool {
        match self.entries.iter_mut().find(|entry| entry.id == id) {
            Some(entry) => {
                entry.unread = false;
                true
            }
            None => false,
        }
    }

    /// Mark everything read; returns how many entries changed.
    pub(crate) fn mark_all_read(&mut self) -> usize {
        let mut changed = 0;
        for entry in &mut self.entries {
            if entry.unread {
                entry.unread = false;
                changed += 1;
            }
        }
        changed
    }

    /// Remove one entry. Returns false when the id is unknown.
    pub(crate) fn dismiss(&mut self, id: u64) -> bool {
        match self.entries.iter().position(|entry| entry.id == id) {
            Some(idx) => {
                self.entries.remove(idx);
                true
            }
            None => false,
        }
    }

    /// Remove everything; returns how many entries were removed.
    pub(crate) fn dismiss_all(&mut self) -> usize {
        let removed = self.entries.len();
        self.entries.clear();
        removed
    }

    /// Render the list for `/inbox`.
    pub(crate) fn render(&self) -> String {
        if self.entries.is_empty() {
            return "Inbox is empty. Background task and swarm worker completions land here."
                .to_string();
        }
        let mut out = format!(
            "Inbox ({} item{}, {} unread):",
            self.entries.len(),
            if self.entries.len() == 1 { "" } else { "s" },
            self.unread_count()
        );
        // Newest first reads better interactively; ids keep it addressable.
        for entry in self.entries.iter().rev() {
            out.push('\n');
            out.push_str("  ");
            out.push_str(&entry.render_line());
        }
        out.push_str("\n  /inbox open <id> · /inbox read <id|all> · /inbox dismiss <id|all>");
        out
    }
}

impl App {
    /// Record a background-task completion so `/inbox` can surface it later.
    pub(crate) fn record_inbox_background_task(&mut self, task: &crate::bus::BackgroundTaskCompleted) {
        let label = crate::message::background_task_display_label(
            &task.tool_name,
            task.display_name.as_deref(),
        );
        let (summary, next_action) = match task.status {
            crate::bus::BackgroundTaskStatus::Completed => (
                format!(
                    "completed in {:.0}s{}",
                    task.duration_secs,
                    task.exit_code
                        .map(|code| format!(" (exit {code})"))
                        .unwrap_or_default()
                ),
                Some("review the output before relying on it".to_string()),
            ),
            _ => (
                format!(
                    "failed after {:.0}s{}",
                    task.duration_secs,
                    task.exit_code
                        .map(|code| format!(" (exit {code})"))
                        .unwrap_or_default()
                ),
                Some("inspect the failure and decide whether to retry".to_string()),
            ),
        };
        let mut details = Vec::new();
        if !task.output_preview.trim().is_empty() {
            details.push(format!(
                "last output: {}",
                task.output_preview.lines().next_back().unwrap_or("")
            ));
        }
        details.push(format!("output file: {}", task.output_file.display()));
        self.completion_inbox.record(
            InboxKind::BackgroundTask,
            clock_label(),
            label,
            summary,
            details,
            next_action,
            task.task_id.clone(),
        );
    }

    /// Record a stalled background task. It keeps running, so the entry stays
    /// open until the real completion refreshes it.
    pub(crate) fn record_inbox_stall(&mut self, task: &crate::bus::BackgroundTaskStalled) {
        let label = crate::message::background_task_display_label(
            &task.tool_name,
            task.display_name.as_deref(),
        );
        self.completion_inbox.record(
            InboxKind::BackgroundTask,
            clock_label(),
            label,
            if task.elapsed_review {
                format!("still running after {:.0}s", task.running_secs)
            } else {
                format!("no output for {}s", task.stall_wake_seconds)
            },
            vec![format!("output file: {}", task.output_file.display())],
            Some("check whether it is stuck or just quiet".to_string()),
            task.task_id.clone(),
        );
    }

    pub(crate) fn completion_inbox(&self) -> &CompletionInbox {
        &self.completion_inbox
    }

    /// Record swarm members that newly finished, failed, blocked, or stopped,
    /// so a worker outcome is still visible after its status notice scrolls by.
    pub(crate) fn record_inbox_swarm_transitions(
        &mut self,
        prev: &[crate::protocol::SwarmMemberStatus],
        next: &[crate::protocol::SwarmMemberStatus],
    ) {
        use std::collections::HashMap;
        let prev_status: HashMap<&str, &str> = prev
            .iter()
            .map(|member| (member.session_id.as_str(), member.status.as_str()))
            .collect();
        for member in next {
            let Some(before) = prev_status.get(member.session_id.as_str()) else {
                // New member: spawning is already visible.
                continue;
            };
            if *before == member.status.as_str() {
                continue;
            }
            let settled = matches!(
                member.status.as_str(),
                "completed"
                    | "done"
                    | "ready"
                    | "failed"
                    | "crashed"
                    | "blocked"
                    | "waiting_network"
                    | "stopped"
            );
            if !settled {
                continue;
            }
            let title = member
                .friendly_name
                .clone()
                .unwrap_or_else(|| member.session_id.chars().take(8).collect());
            let mut details = vec![format!("status: {} → {}", before, member.status)];
            if let Some(label) = &member.task_label {
                details.push(format!("task: {label}"));
            }
            if let Some(detail) = &member.detail {
                details.push(format!("detail: {detail}"));
            }
            self.completion_inbox.record(
                InboxKind::SwarmWorker,
                clock_label(),
                title,
                format!("worker {}", member.status),
                details,
                Some(match member.status.as_str() {
                    "completed" | "done" | "ready" => "review its report and integrate the work",
                    "failed" | "crashed" => "inspect the failure before retrying",
                    "blocked" | "waiting_network" => "unblock it or reassign the task",
                    _ => "decide whether the remaining work needs another worker",
                }
                .to_string()),
                member.session_id.clone(),
            );
        }
    }

    pub(crate) fn completion_inbox_mut(&mut self) -> &mut CompletionInbox {
        &mut self.completion_inbox
    }
}

/// Local wall-clock label for a new inbox entry, e.g. `14:03:21`.
fn clock_label() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(inbox: &mut CompletionInbox, title: &str) {
        inbox.record(
            InboxKind::BackgroundTask,
            "12:00:00",
            title,
            "completed",
            vec!["exit 0".to_string()],
            Some("read output".to_string()),
            format!("task-{title}"),
        );
    }

    #[test]
    fn empty_inbox_has_guidance() {
        let inbox = CompletionInbox::new();
        assert!(inbox.is_empty());
        assert!(inbox.render().contains("Inbox is empty"));
    }

    #[test]
    fn entries_get_monotonic_ids_and_render_newest_first() {
        let mut inbox = CompletionInbox::new();
        record(&mut inbox, "first");
        record(&mut inbox, "second");
        assert_eq!(inbox.len(), 2);
        assert_eq!(inbox.get(1).unwrap().title, "first");
        assert_eq!(inbox.get(2).unwrap().title, "second");
        let rendered = inbox.render();
        assert!(rendered.starts_with("Inbox (2 items, 2 unread):"));
        assert!(rendered.find("second").unwrap() < rendered.find("first").unwrap());
        assert!(rendered.contains("● #2"));
    }

    #[test]
    fn same_source_refreshes_instead_of_duplicating() {
        let mut inbox = CompletionInbox::new();
        record(&mut inbox, "build");
        record(&mut inbox, "build");
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox.get(1).unwrap().id, 1);
        assert!(inbox.get(1).unwrap().unread);
    }

    #[test]
    fn read_and_dismiss_lifecycle() {
        let mut inbox = CompletionInbox::new();
        record(&mut inbox, "a");
        record(&mut inbox, "b");
        assert_eq!(inbox.unread_count(), 2);
        assert!(inbox.mark_read(1));
        assert!(!inbox.mark_read(99));
        assert_eq!(inbox.unread_count(), 1);
        assert_eq!(inbox.mark_all_read(), 1);
        assert_eq!(inbox.unread_count(), 0);
        assert!(inbox.dismiss(1));
        assert!(!inbox.dismiss(1));
        assert_eq!(inbox.dismiss_all(), 1);
        assert!(inbox.is_empty());
    }

    #[test]
    fn bounded_and_read_entries_are_evicted_first() {
        let mut inbox = CompletionInbox::new();
        for idx in 0..MAX_ENTRIES {
            record(&mut inbox, &format!("t{idx}"));
        }
        // Mark the oldest read, then overflow: the read one goes, not t1.
        assert!(inbox.mark_read(1));
        record(&mut inbox, "overflow");
        assert_eq!(inbox.len(), MAX_ENTRIES);
        assert!(inbox.get(1).is_none());
        assert!(inbox.get(2).is_some());
        assert!(inbox.get(MAX_ENTRIES as u64 + 1).is_some());
    }

    #[test]
    fn detail_includes_source_and_next_action() {
        let mut inbox = CompletionInbox::new();
        record(&mut inbox, "build");
        let detail = inbox.get(1).unwrap().render_detail();
        assert!(detail.starts_with("#1 background · build · 12:00:00"));
        assert!(detail.contains("exit 0"));
        assert!(detail.contains("→ read output"));
        assert!(detail.contains("source: task-build"));
    }
}

#[cfg(test)]
mod command_tests {
    use super::{CompletionInbox, InboxKind};
    use crate::tui::app::tests::create_test_app;

    fn seed(app: &mut crate::tui::app::App, title: &str) {
        app.completion_inbox_mut().record(
            InboxKind::BackgroundTask,
            "12:00:00",
            title,
            "completed",
            vec!["exit 0".to_string()],
            Some("review it".to_string()),
            format!("task-{title}"),
        );
    }

    #[test]
    fn inbox_command_renders_empty_state() {
        let mut app = create_test_app();
        assert!(super::super::commands::handle_session_command(
            &mut app,
            "/inbox"
        ));
        assert!(
            app.display_messages
                .last()
                .is_some_and(|m| m.content.contains("Inbox is empty"))
        );
    }

    #[test]
    fn inbox_open_marks_read_and_shows_detail() {
        let mut app = create_test_app();
        seed(&mut app, "build");
        assert_eq!(app.completion_inbox().unread_count(), 1);
        assert!(super::super::commands::handle_session_command(
            &mut app,
            "/inbox open #1"
        ));
        let content = &app.display_messages.last().unwrap().content;
        assert!(content.contains("#1 background · build"));
        assert!(content.contains("source: task-build"));
        assert_eq!(app.completion_inbox().unread_count(), 0);
    }

    #[test]
    fn inbox_read_and_dismiss_all() {
        let mut app = create_test_app();
        seed(&mut app, "a");
        seed(&mut app, "b");
        assert!(super::super::commands::handle_session_command(
            &mut app,
            "/inbox read all"
        ));
        assert_eq!(app.completion_inbox().unread_count(), 0);
        assert!(super::super::commands::handle_session_command(
            &mut app,
            "/inbox dismiss all"
        ));
        assert!(app.completion_inbox().is_empty());
    }

    #[test]
    fn inbox_rejects_bad_targets_and_unknown_subcommands() {
        let mut app = create_test_app();
        seed(&mut app, "a");
        for cmd in ["/inbox open 99", "/inbox open abc", "/inbox frobnicate"] {
            assert!(super::super::commands::handle_session_command(
                &mut app, cmd
            ));
            assert!(
                app.display_messages
                    .last()
                    .is_some_and(|m| m.role == "error"),
                "{cmd} should report an error"
            );
        }
        // A failed open must not consume the entry.
        assert_eq!(app.completion_inbox().len(), 1);
        assert_eq!(app.completion_inbox().unread_count(), 1);
    }

    #[test]
    fn swarm_transitions_record_settled_members_only() {
        use crate::protocol::SwarmMemberStatus;

        fn member(id: &str, status: &str) -> SwarmMemberStatus {
            SwarmMemberStatus {
                session_id: id.to_string(),
                friendly_name: Some(format!("{id}-name")),
                status: status.to_string(),
                detail: None,
                task_label: Some("lane".to_string()),
                role: None,
                is_headless: None,
                live_attachments: None,
                status_age_secs: None,
                output_tail: None,
                report_back_to_session_id: None,
                todo_progress: None,
                todo_items: Vec::new(),
                runtime: Default::default(),
            }
        }

        let mut app = create_test_app();
        let prev = vec![
            member("a", "running"),
            member("b", "running"),
            member("c", "thinking"),
        ];
        let next = vec![
            member("a", "completed"),
            member("b", "thinking"),
            member("c", "ready"),
        ];
        app.record_inbox_swarm_transitions(&prev, &next);
        assert_eq!(app.completion_inbox().len(), 2);
        let completed = app.completion_inbox().get(1).unwrap();
        assert_eq!(completed.title, "a-name");
        // A worker that finished successfully is published as `ready`.
        let ready = app.completion_inbox().get(2).unwrap();
        assert_eq!(ready.title, "c-name");
        assert!(
            ready
                .next_action
                .as_deref()
                .is_some_and(|hint| hint.contains("review its report")),
            "ready workers should get the success next-action hint: {:?}",
            ready.next_action
        );
        // Active churn stays out of the inbox.
        assert_eq!(app.completion_inbox().unread_count(), 2);
    }
}
