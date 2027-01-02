//! Read-only preview failures fall back to uncached/streaming paths.

pub(super) fn preview_result<T, E: std::fmt::Display>(
    result: Result<T, E>,
    operation: &str,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            crate::logging::debug(&format!("Session preview {operation} unavailable: {error}"));
            None
        }
    }
}

use super::*;

impl SessionPicker {
    pub(super) fn load_external_preview_for_target(
        resume_target: ResumeTarget,
        external_path: Option<String>,
    ) -> Option<loading::ExternalPreview> {
        match resume_target {
            ResumeTarget::JcodeSession { session_id } => {
                let Ok(session) = Session::load(&session_id) else {
                    return None;
                };
                Some(loading::ExternalPreview {
                    messages: build_messages_preview(&session),
                    search: Default::default(),
                })
            }
            ResumeTarget::ClaudeCodeSession { session_id, .. } => external_path
                .as_deref()
                .and_then(|path| {
                    loading::load_claude_code_external_preview(std::path::Path::new(path))
                })
                .or_else(|| loading::load_claude_code_external_preview_by_id(&session_id)),
            ResumeTarget::CodexSession { session_id, .. } => external_path
                .as_deref()
                .and_then(|path| loading::load_codex_external_preview(std::path::Path::new(path)))
                .or_else(|| loading::load_codex_external_preview_by_id(&session_id)),
            ResumeTarget::PiSession { session_path } => {
                loading::load_pi_external_preview(std::path::Path::new(&session_path))
            }
            ResumeTarget::OpenCodeSession {
                session_id,
                session_path,
            } => loading::load_opencode_external_preview(
                std::path::Path::new(external_path.as_deref().unwrap_or(&session_path)),
                &session_id,
            ),
            ResumeTarget::CursorSession { .. } => external_path
                .as_deref()
                .and_then(|path| loading::load_cursor_external_preview(std::path::Path::new(path))),
        }
    }
}
