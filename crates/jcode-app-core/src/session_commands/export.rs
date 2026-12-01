//! Purpose: Capture a detached transcript snapshot through the shared session renderer and format it as Markdown or plain text.
//! Invariants: Capture borrows the session only synchronously and copies rows; reply ordinals count rendered assistant replies, never tool rows; output redacts secrets and neutralizes terminal controls without mutating stored data.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/export.rs
//! ├── crates/jcode-app-core/src/session_commands/lookup.rs
//! ├── crates/jcode-base/src/message.rs
//! └── crates/jcode-base/src/session.rs
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/session_commands/export.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/session_commands/service_tests.rs
//! └── crates/jcode-app-core/src/session_commands/services.rs

use crate::session::{RenderedMessage, Session, render_messages_and_images_with_compacted_history};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Text,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Text => "txt",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportSelection {
    All,
    /// 1 is the latest assistant reply, 2 the one before it, matching `/copy N`.
    LatestReply(usize),
}

/// Detached rendered rows. Rendering and file delivery never touch the live session.
#[derive(Debug, Clone)]
pub struct ExportSnapshot {
    pub session_id: String,
    pub title: Option<String>,
    pub revision: String,
    pub selection: ExportSelection,
    /// Stored messages before this index were compacted out of model context.
    pub compacted_count: usize,
    pub rows: Vec<RenderedMessage>,
}

/// Changes whenever messages are added, replaced or rewound. Not monotonic and
/// not durable CAS: it only binds an export to the transcript the caller saw.
pub fn transcript_revision(session: &Session) -> String {
    format!(
        "transcript-v1:{}:{}",
        session.updated_at.timestamp_nanos_opt().unwrap_or_default(),
        session.messages.len()
    )
}

impl ExportSnapshot {
    /// Returns `None` only when the requested reply does not exist.
    pub fn capture(session: &Session, selection: ExportSelection) -> Option<Self> {
        let (mut rows, _, info) =
            render_messages_and_images_with_compacted_history(session, usize::MAX);
        // The renderer's lazy-window notice is UI text; export states provenance itself.
        if info.is_some() && rows.first().is_some_and(|r| r.stored_index.is_none()) {
            rows.remove(0);
        }
        if let ExportSelection::LatestReply(n) = selection {
            let mut replies: Vec<usize> = Vec::new();
            for row in rows.iter().filter(|r| r.role == "assistant") {
                if let Some(index) = row.stored_index
                    && replies.last() != Some(&index)
                {
                    replies.push(index);
                }
            }
            let wanted = *replies.get(replies.len().checked_sub(n)?)?;
            rows.retain(|r| r.role == "assistant" && r.stored_index == Some(wanted));
        }
        for row in &mut rows {
            row.content = crate::message::redact_secrets(&row.content);
        }
        Some(Self {
            session_id: session.id.clone(),
            title: session
                .display_title()
                .map(|t| super::lookup::sanitize_title(&crate::message::redact_secrets(t))),
            revision: transcript_revision(session),
            selection,
            compacted_count: session
                .compaction
                .as_ref()
                .map_or(0, |c| c.compacted_count.min(session.messages.len())),
            rows,
        })
    }
}

/// Normalize CRLF and replace other control characters, so viewing an export
/// in a terminal cannot replay escape sequences. Printable Unicode is unchanged.
fn neutralize(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '\u{FFFD}'
            } else {
                c
            }
        })
        .collect()
}

/// A fence longer than any backtick run keeps embedded code fences literal.
fn fenced(body: &str) -> String {
    let (mut longest, mut run) = (0, 0);
    for c in body.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat((longest + 1).max(3));
    let newline = if body.ends_with('\n') { "" } else { "\n" };
    format!("{fence}\n{body}{newline}{fence}\n")
}

fn label(row: &RenderedMessage) -> String {
    let label = match row.role.as_str() {
        "user" => "User".to_owned(),
        "assistant" => "Assistant".to_owned(),
        "tool" => format!(
            "Tool result: {}",
            row.tool_data.as_ref().map_or("tool", |t| t.name.as_str())
        ),
        other => other.to_owned(),
    };
    super::lookup::sanitize_title(&label)
}

pub fn render(snapshot: &ExportSnapshot, format: ExportFormat) -> String {
    let markdown = format == ExportFormat::Markdown;
    if let ExportSelection::LatestReply(_) = snapshot.selection {
        // Copy semantics: only the reply body.
        let body: Vec<_> = snapshot
            .rows
            .iter()
            .map(|r| neutralize(&r.content))
            .collect();
        return body.join("\n\n");
    }
    let title = snapshot.title.as_deref().unwrap_or(&snapshot.session_id);
    let mut out = if markdown {
        format!(
            "# Transcript: {title}\n\n- Session: `{}`\n- Revision: `{}`\n",
            snapshot.session_id, snapshot.revision
        )
    } else {
        format!(
            "Transcript: {title}\nSession: {}\nRevision: {}\n",
            snapshot.session_id, snapshot.revision
        )
    };
    let mut in_compacted = snapshot.compacted_count > 0;
    if in_compacted {
        out.push_str(&format!(
            "\n{}Compacted history: the first {} stored messages were summarized out of model context and are reproduced below.\n",
            if markdown { "> " } else { "" },
            snapshot.compacted_count
        ));
    }
    for row in &snapshot.rows {
        if in_compacted
            && row
                .stored_index
                .is_some_and(|i| i >= snapshot.compacted_count)
        {
            in_compacted = false;
            out.push_str("\n--- End of compacted history ---\n");
        }
        let body = neutralize(&row.content);
        let label = label(row);
        if markdown {
            out.push_str(&format!("\n## {label}\n\n"));
            if row.role == "tool" {
                out.push_str(&fenced(&body));
            } else {
                out.push_str(&body);
                out.push('\n');
            }
        } else {
            out.push_str(&format!("\n[{label}]\n{body}\n"));
        }
    }
    out
}
