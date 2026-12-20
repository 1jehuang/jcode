//! Completion events carry only a small excerpt. `bg output` still reads the
//! original file, including any lines omitted here.

use super::{BackgroundTaskStatus, TaskStatusFile};
use crate::message::{redact_preview_secrets, strip_ansi_escape_sequences};
use jcode_tool_types::failure::parse_known_tool_failure;

const PREVIEW_BYTES: usize = 500;

fn clipped(text: String) -> String {
    if text.len() <= PREVIEW_BYTES {
        return text;
    }
    format!("{}...", crate::util::truncate_str(&text, PREVIEW_BYTES - 3))
}

impl TaskStatusFile {
    pub(super) fn completion_preview(&self, output: String) -> String {
        if self.status != BackgroundTaskStatus::Failed {
            return clipped(output);
        }
        let error = self
            .error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        // These are transport failures, not failures of a command quoted in
        // partial output. Other consumers also rely on the marker at byte 0.
        if let Some(error) = error
            && (self.outcome_unknown() || error.starts_with("Task orphaned:"))
        {
            return clipped(redact_preview_secrets(error));
        }
        let error = error.filter(|s| !s.starts_with("Command exited with code "));
        if output.len() <= PREVIEW_BYTES && error.is_none() {
            return output;
        }

        // A build can have pages of both setup and backtrace *after* the
        // actual error. Neither the first nor the last 500 bytes suffice.
        let diagnostic = parse_known_tool_failure(&output).filter(|f| !f.is_exit_only());
        if output.len() <= PREVIEW_BYTES && diagnostic.is_some() {
            return output;
        }
        let reason = diagnostic
            .map(|f| f.reason)
            .or_else(|| error.map(strip_ansi_escape_sequences));
        let Some(reason) = reason else {
            return clipped(output);
        };
        let reason = redact_preview_secrets(reason.trim());
        // Keep the reason marked even when combining a panic location with
        // its next line, or when the only evidence came from the status file.
        let summary = format!("Error: {reason}");
        if summary.len() > PREVIEW_BYTES {
            let half = (PREVIEW_BYTES - '…'.len_utf8()) / 2;
            return format!(
                "{}…{}",
                crate::util::truncate_str(&summary, half),
                &summary[summary.ceil_char_boundary(summary.len() - half)..]
            );
        }
        if summary.len() + 4 >= PREVIEW_BYTES
            || output.trim().is_empty()
            || output.trim() == reason
            || output.trim() == summary
        {
            return summary;
        }
        let context = crate::util::truncate_str(&output, PREVIEW_BYTES);
        clipped(format!("{summary}\n{}", redact_preview_secrets(context)))
    }
}
