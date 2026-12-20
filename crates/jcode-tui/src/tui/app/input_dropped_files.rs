use super::*;
use crate::message::video;
use std::path::Path;

fn format_dropped_path(path: &Path, quote_for_batch: bool) -> String {
    let value = path.to_string_lossy();
    if quote_for_batch
        && value
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '\\' | '\'' | '"'))
    {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.into_owned()
    }
}

fn load_attachment(path: &Path) -> Result<Option<(String, String)>> {
    if video::media_type(path).is_some() {
        return video::load(path).map(Some);
    }
    Ok(
        paste_guard::load_dropped_image(path).map(|(media_type, bytes)| {
            (
                media_type,
                base64::engine::general_purpose::STANDARD.encode(bytes),
            )
        }),
    )
}

pub(super) struct DroppedFiles {
    pub text: String,
    pub attachments: Vec<(String, String)>,
    files: usize,
    error: Option<String>,
}

impl DroppedFiles {
    pub fn parse(text: &str, offset: usize) -> Option<Self> {
        // The shared path parser refuses SSH before it even stats a path.
        let paths = parse_dropped_paths(text)?;
        let mut attachments = Vec::new();
        let mut parts = Vec::with_capacity(paths.len());
        let mut error = None;
        for path in &paths {
            match load_attachment(path) {
                Ok(Some((media_type, data))) => {
                    parts.push(attachment::marker(
                        &media_type,
                        offset + attachments.len() + 1,
                    ));
                    attachments.push((media_type, data));
                    continue;
                }
                Ok(None) => {}
                Err(reason) => {
                    error = Some(format!("Video not attached. Kept file path. {reason}"))
                }
            }
            parts.push(format_dropped_path(path, paths.len() > 1 || offset > 0));
        }
        // A regular file followed by an attachment is a prompt, not a slash
        // command or a shell command, including when queued with Ctrl+Enter.
        if !attachments.is_empty()
            && let Some(first) = parts.first_mut()
            && first.starts_with(['/', '!'])
        {
            first.insert(0, '"');
            first.push('"');
        }
        let files = paths.len() - attachments.len();
        Some(Self {
            text: parts.join(" "),
            attachments,
            files,
            error,
        })
    }

    fn notice(&self) -> String {
        self.error.clone().unwrap_or_else(|| {
            let summary = attachment::summary(
                self.attachments.iter().map(|(mime, _)| mime.as_str()),
                self.files,
            );
            format!("Dropped {summary}")
        })
    }

    pub fn insert(self, app: &mut App) {
        let notice = self.notice();
        app.pending_images.extend(self.attachments);
        insert_input_text(app, &self.text);
        app.set_status_notice(notice);
    }
}

/// Some terminals type a multi-file drop one character at a time. A previous
/// path may already have been promoted. Only skip a prefix of real attachment
/// tags, never search for file names embedded in arbitrary prose.
pub(super) fn promote_paths(app: &mut App, submitting: bool) -> bool {
    let mut suffix = app.input.as_str();
    if !app.pending_images.is_empty() {
        use crate::tui::TuiState;
        while let Some(tag) = attachment::MARKER.captures(suffix) {
            let Some(matched) = tag.get(0) else { break };
            if matched.start() != 0
                || !tag[2]
                    .parse()
                    .is_ok_and(|n| app.input_has_attachment(&tag[1], n))
            {
                break;
            }
            suffix = suffix[matched.end()..].trim_start();
        }
    }
    if suffix.is_empty() {
        return false;
    }
    let Some(drop) = DroppedFiles::parse(suffix, app.pending_images.len()) else {
        return false;
    };
    // Quoting in partial key streams must survive until the entire drop is
    // received, otherwise spaces in a file name become ambiguous.
    if !submitting && drop.attachments.is_empty() {
        return false;
    }
    if drop.text == suffix {
        if let Some(error) = drop.error {
            app.set_status_notice(error);
        }
        return false;
    }
    let start = app.input.len() - suffix.len();
    let notice = drop.notice();
    app.remember_input_undo_state();
    app.input.truncate(start);
    app.input.push_str(&drop.text);
    app.pending_images.extend(drop.attachments);
    app.cursor_pos = app.input.len();
    app.reset_tab_completion();
    app.sync_model_picker_preview_from_input();
    app.set_status_notice(notice);
    true
}
