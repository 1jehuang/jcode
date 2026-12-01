//! Purpose: Sanitize a report draft and record whether it was drafted, sent with a receipt, queued, or not sent and why.
//! Invariants: Text is redacted before any write or send; no not-sent outcome counts as leaving the machine; only caller-supplied text is included, never memory or transcripts.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/feedback/report.rs
//! ├── crates/jcode-app-core/src/tool/feedback/report_tests.rs
//! ├── crates/jcode-base/src/lib.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── external: anyhow [runtime]
//! ├── external: std [runtime]
//! └── external: uuid [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/feedback/report.rs
//! ├── crates/jcode-app-core/src/tool/feedback.rs
//! └── crates/jcode-app-core/src/tool/feedback/report_tests.rs
use anyhow::Result;
use std::path::{Path, PathBuf};

/// Where a report ended up. Only `Sent` and `Queued` mean it left the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportOutcome {
    /// Written to a local draft file only; nothing was sent.
    Drafted {
        path: PathBuf,
    },
    /// Sent; `receipt` is exactly what the endpoint returned.
    Sent {
        receipt: String,
        draft: Option<PathBuf>,
    },
    /// Handed to a fire-and-forget queue that returns no receipt.
    Queued {
        draft: Option<PathBuf>,
    },
    NotSentTelemetryDisabled {
        draft: Option<PathBuf>,
    },
    NotSentEmptyAfterSanitizing,
    SendFailed {
        error: String,
        draft: Option<PathBuf>,
    },
}

impl ReportOutcome {
    pub fn left_machine(&self) -> bool {
        matches!(self, Self::Sent { .. } | Self::Queued { .. })
    }

    pub fn message(&self) -> String {
        let draft = |d: &Option<PathBuf>| {
            d.as_ref()
                .map(|p| format!(" Draft kept at {}.", p.display()))
                .unwrap_or_default()
        };
        match self {
            Self::Drafted { path } => format!("Report drafted at {}; not sent.", path.display()),
            Self::Sent { receipt, draft: d } => {
                format!("Report sent. Receipt: {receipt}.{}", draft(d))
            }
            Self::Queued { draft: d } => format!(
                "Feedback queued for the Jcode maintainer; delivery is not confirmed.{}",
                draft(d)
            ),
            Self::NotSentTelemetryDisabled { draft: d } => format!(
                "Feedback was not sent because telemetry is disabled. The user can use /telemetry to change that setting.{}",
                draft(d)
            ),
            Self::NotSentEmptyAfterSanitizing => {
                "Feedback was not sent: nothing was left after removing private data.".into()
            }
            Self::SendFailed { error, draft: d } => {
                format!("Feedback was not sent: {error}.{}", draft(d))
            }
        }
    }
}

/// Sends sanitized report text. `Ok(Some(receipt))` is a confirmed send,
/// `Ok(None)` a queue hand-off without a receipt.
pub trait ReportSender {
    fn send(&self, sanitized: &str) -> Result<Option<String>>;
}

/// Production sender: the telemetry background queue, which returns no receipt.
pub struct TelemetryQueueSender;

impl ReportSender for TelemetryQueueSender {
    fn send(&self, sanitized: &str) -> Result<Option<String>> {
        crate::telemetry::record_feedback(sanitized);
        Ok(None)
    }
}

/// Redacts secret-looking values, then strips control characters and caps length.
pub fn sanitize_report(raw: &str) -> String {
    // shortcut: mirrors jcode_usage_types::sanitize_feedback_text (not a dependency of this
    // crate); record_feedback re-applies the original. Call it directly once the dep exists.
    // The preview redactor also catches plain `sk-` vendor keys and inline `KEY=value`.
    crate::message::redact_preview_secrets(raw)
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
        .collect::<String>()
        .trim()
        .chars()
        .take(2000)
        .collect()
}

/// What to do with a report. Only the text the caller passes is included;
/// memory or transcript content is never gathered here.
pub struct ReportRequest<'a> {
    pub raw: &'a str,
    pub draft_dir: Option<&'a Path>,
    pub send: bool,
    pub telemetry_enabled: bool,
}

pub fn submit(request: ReportRequest<'_>, sender: &dyn ReportSender) -> Result<ReportOutcome> {
    let text = sanitize_report(request.raw);
    if text.is_empty() {
        return Ok(ReportOutcome::NotSentEmptyAfterSanitizing);
    }
    let draft = request
        .draft_dir
        .map(|dir| write_draft(dir, &text))
        .transpose()?;
    if !request.send {
        return Ok(match draft {
            Some(path) => ReportOutcome::Drafted { path },
            None => anyhow::bail!("report neither drafted nor sent"),
        });
    }
    if !request.telemetry_enabled {
        return Ok(ReportOutcome::NotSentTelemetryDisabled { draft });
    }
    Ok(match sender.send(&text) {
        Ok(Some(receipt)) => ReportOutcome::Sent { receipt, draft },
        Ok(None) => ReportOutcome::Queued { draft },
        Err(error) => ReportOutcome::SendFailed {
            error: error.to_string(),
            draft,
        },
    })
}

fn write_draft(dir: &Path, text: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("report-{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&path, text)?;
    Ok(path)
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
