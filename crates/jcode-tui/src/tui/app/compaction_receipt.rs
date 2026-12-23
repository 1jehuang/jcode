//! Post-compaction receipt: what was summarized, where it happened, which
//! model did it, and what pending work survived.
//!
//! The provider-facing transcript is replaced during compaction, so the short
//! receipt is the only durable hint of what the summary covers. It is kept
//! bounded (one line per field, capped todo preview) because it is pushed into
//! the chat transcript and stays there for the rest of the session.

use crate::todo::TodoItem;

use super::App;

/// Todo previews are capped so a large plan cannot turn the receipt into a
/// second copy of the todo list.
const MAX_TODO_PREVIEW: usize = 3;
const MAX_TODO_CHARS: usize = 60;
const MAX_PATH_CHARS: usize = 72;

/// Everything the receipt renders, gathered at compaction time.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CompactionReceipt {
    pub strategy: String,
    pub pre_tokens: Option<u64>,
    pub post_tokens: Option<u64>,
    pub messages_compacted: Option<usize>,
    pub messages_dropped: Option<usize>,
    pub duration_ms: Option<u64>,
    pub working_dir: Option<String>,
    pub model: Option<String>,
    /// Pending/in-progress todos that survived the compaction.
    pub pending_todos: Vec<String>,
    pub total_todos: usize,
}

impl CompactionReceipt {
    /// Collect the receipt for `event` from live app state.
    pub(super) fn collect(app: &App, event: &crate::compaction::CompactionEvent) -> Self {
        let strategy = if event.messages_dropped.is_some() {
            "emergency".to_string()
        } else {
            App::format_compaction_strategy_label(&event.trigger).to_string()
        };
        let (todos, _, _, _) = &*app.current_todo_state();
        let pending_todos = todos
            .iter()
            .filter(|todo| !is_settled(todo))
            .map(preview_todo)
            .collect();
        Self {
            strategy,
            pre_tokens: event.pre_tokens,
            post_tokens: event.post_tokens,
            messages_compacted: event.messages_compacted,
            messages_dropped: event.messages_dropped,
            duration_ms: event.duration_ms,
            working_dir: std::env::current_dir()
                .ok()
                .map(|dir| dir.display().to_string()),
            model: Some(app.current_model_for_fallback()),
            pending_todos,
            total_todos: todos.len(),
        }
    }

    /// Render as a compact multi-line block. Bounded: one optional identity
    /// line, one optional work line, and at most `MAX_TODO_PREVIEW` todos.
    pub(crate) fn render(&self) -> String {
        let mut lines = Vec::with_capacity(6);
        lines.push(format!("{} compaction receipt", marker()));
        if let Some(model) = &self.model {
            let mut line = format!("model {model}");
            if let Some(dir) = &self.working_dir {
                line.push_str(&format!(" · cwd {}", truncate(dir, MAX_PATH_CHARS)));
            }
            lines.push(line);
        }
        lines.push(self.render_units());
        if self.total_todos > 0 {
            lines.push(self.render_todos());
        }
        lines.join("\n")
    }

    pub(crate) fn render_units(&self) -> String {
        let mut parts = Vec::new();
        if let Some(count) = self.messages_compacted.filter(|count| *count > 0) {
            parts.push(format!("{count} message{} summarized", plural(count)));
        }
        if let Some(count) = self.messages_dropped.filter(|count| *count > 0) {
            parts.push(format!("{count} message{} dropped", plural(count)));
        }
        match (self.pre_tokens, self.post_tokens) {
            (Some(pre), Some(post)) => {
                parts.push(format!("~{} → ~{} tokens", number(pre), number(post)))
            }
            (Some(pre), None) => parts.push(format!("from ~{} tokens", number(pre))),
            (None, Some(post)) => parts.push(format!("now ~{} tokens", number(post))),
            (None, None) => {}
        }
        if let Some(ms) = self.duration_ms.filter(|ms| *ms > 0) {
            parts.push(format_duration(ms));
        }
        if parts.is_empty() {
            format!("{}: no measured effect", self.strategy)
        } else {
            format!("{}: {}", self.strategy, parts.join(", "))
        }
    }

    fn render_todos(&self) -> String {
        let mut line = format!(
            "pending work: {} of {} todo{} still open",
            self.pending_todos.len(),
            self.total_todos,
            plural(self.total_todos),
        );
        if self.pending_todos.is_empty() {
            line = format!("pending work: all {} todo{} complete", self.total_todos, plural(self.total_todos));
        }
        for todo in self.pending_todos.iter().take(MAX_TODO_PREVIEW) {
            line.push_str("\n  · ");
            // Bound again here: a receipt can be built from any source, and a
            // single long todo must not turn into a wall of text.
            line.push_str(&truncate(todo, MAX_TODO_CHARS));
        }
        if self.pending_todos.len() > MAX_TODO_PREVIEW {
            line.push_str(&format!(
                "\n  · +{} more",
                self.pending_todos.len() - MAX_TODO_PREVIEW
            ));
        }
        line
    }
}

fn marker() -> &'static str {
    "📦"
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn is_settled(todo: &TodoItem) -> bool {
    matches!(todo.status.as_str(), "completed" | "cancelled")
}

fn preview_todo(todo: &TodoItem) -> String {
    let text = todo.content.trim();
    let text = text.lines().next().unwrap_or(text).trim();
    truncate(text, MAX_TODO_CHARS)
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(text.len()) + 3);
    for (idx, ch) in text.chars().enumerate() {
        if idx == max_chars {
            out.push('…');
            return out;
        }
        out.push(ch);
    }
    out
}

fn number(value: u64) -> String {
    App::format_compaction_number(value)
}

fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt() -> CompactionReceipt {
        CompactionReceipt {
            strategy: "proactive".to_string(),
            pre_tokens: Some(180_000),
            post_tokens: Some(40_000),
            messages_compacted: Some(100),
            messages_dropped: None,
            duration_ms: Some(1500),
            working_dir: Some("/home/atheer/jcode".to_string()),
            model: Some("test-model".to_string()),
            pending_todos: Vec::new(),
            total_todos: 0,
        }
    }

    #[test]
    fn renders_identity_and_measured_effect() {
        let rendered = receipt().render();
        assert_eq!(
            rendered,
            "📦 compaction receipt\nmodel test-model · cwd /home/atheer/jcode\nproactive: 100 messages summarized, ~180,000 → ~40,000 tokens, 1.5s"
        );
    }

    #[test]
    fn empty_counts_render_without_measured_effect() {
        let empty = CompactionReceipt {
            strategy: "automatic".to_string(),
            ..CompactionReceipt::default()
        };
        assert_eq!(
            empty.render(),
            "📦 compaction receipt\nautomatic: no measured effect"
        );
    }

    #[test]
    fn remote_receipt_uses_remote_model_and_no_local_cwd() {
        let remote = CompactionReceipt {
            model: Some("remote-model".to_string()),
            working_dir: None,
            ..receipt()
        };
        let rendered = remote.render();
        assert!(rendered.contains("model remote-model\n"));
        assert!(!rendered.contains("cwd"));
    }

    #[test]
    fn pending_todos_are_bounded_and_truncated() {
        let many = CompactionReceipt {
            pending_todos: vec![
                "first pending task".to_string(),
                "second pending task".to_string(),
                "third pending task".to_string(),
                "fourth pending task".to_string(),
            ],
            total_todos: 5,
            ..receipt()
        };
        let rendered = many.render();
        assert!(rendered.contains("pending work: 4 of 5 todos still open"));
        assert!(rendered.contains("· first pending task"));
        assert!(rendered.contains("· third pending task"));
        assert!(!rendered.contains("fourth pending task"));
        assert!(rendered.contains("· +1 more"));

        let long = CompactionReceipt {
            pending_todos: vec!["x".repeat(MAX_TODO_CHARS + 10)],
            total_todos: 1,
            ..receipt()
        };
        let rendered = long.render();
        assert!(rendered.contains('…'));
        // header + identity + units + pending-work summary + one todo preview
        assert_eq!(rendered.lines().count(), 5);
        // The preview itself stays within the character budget.
        let preview = rendered.lines().last().unwrap();
        assert!(preview.chars().count() <= MAX_TODO_CHARS + 6);
    }

    #[test]
    fn all_complete_todos_report_completion() {
        let done = CompactionReceipt {
            pending_todos: Vec::new(),
            total_todos: 3,
            ..receipt()
        };
        assert!(done.render().contains("pending work: all 3 todos complete"));
    }
}
