use super::*;

// The resume path needs the full PreviewLoadResult (model and provider
// key included), so it cannot reuse a bare-messages test helper.
pub(in crate::tui::session_picker) fn load_pi_external_preview(
    path: &Path,
) -> Option<PreviewLoadResult> {
    load_pi_session_info(path)
        .ok()
        .flatten()
        .map(|(session, search)| PreviewLoadResult {
            model: session.model,
            provider_key: session.provider_key,
            preview: session.messages_preview,
            search,
            extras: super::super::PreviewExtras::default(),
        })
}

pub(super) fn load_external_pi_sessions(scan_limit: usize) -> Vec<SessionInfo> {
    let Ok(root) = crate::storage::user_home_path(".pi/agent/sessions") else {
        return Vec::new();
    };
    if !root.exists() {
        return Vec::new();
    }

    let paths = collect_recent_files_recursive(&root, "jsonl", scan_limit);
    parallel_map(paths, |path| load_pi_session_stub(&path).ok().flatten())
        .into_iter()
        .flatten()
        .collect()
}

/// Lines of a Pi transcript the stub pass reads while extracting the
/// model/provider. Model switches are usually near the start, so the prefix
/// covers the common cases without reading every line of a large transcript.
pub(crate) const PI_STUB_SCAN_LINES: usize = 200;

/// Bytes of transcript tail the stub pass additionally reads to catch a model
/// switch after the scanned prefix. The full preview only loads for the
/// selected session, so a conversation hidden because its current model does
/// not match a `model:` filter could never be selected to recover; the tail
/// lets the latest model change override the prefix without reading the whole
/// multi-MB transcript.
const PI_STUB_TAIL_BYTES: u64 = 64 * 1024;

/// Bounded scan of Pi transcript lines for the model/provider behind the
/// `model:`/`provider:` qualifiers. Mirrors `load_pi_session_info`'s rules
/// (`model_change` entries, message-level `model` field) but stops after
/// [`PI_STUB_SCAN_LINES`] lines so the stub pass stays cheap; both values can
/// evolve mid-session, and the last one seen in the prefix wins.
fn scan_pi_model_provider(
    lines: impl Iterator<Item = std::io::Result<String>>,
) -> (Option<String>, Option<String>) {
    let mut model: Option<String> = None;
    let mut provider_key: Option<String> = Some("pi".to_string());
    for line in lines.take(PI_STUB_SCAN_LINES) {
        let (line_model, line_provider) = pi_model_provider_from_line(&line);
        provider_key = line_provider.or(provider_key);
        model = line_model.or(model);
    }
    (model, provider_key)
}

/// One JSONL line's model/provider evidence, if any: `model_change` entries
/// carry both, message entries carry the message-level `model` field.
fn pi_model_provider_from_line(line: &std::io::Result<String>) -> (Option<String>, Option<String>) {
    let Ok(line) = line else {
        return (None, None);
    };
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return (None, None);
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return (None, None);
    };
    match value.get("type").and_then(|v| v.as_str()) {
        Some("model_change") => {
            let provider = value
                .get("provider")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let model = value
                .get("modelId")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            (model, provider)
        }
        Some("message") => {
            let model = value
                .get("message")
                .and_then(|message| message.get("model"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            (model, None)
        }
        _ => (None, None),
    }
}

/// Read a bounded transcript tail and let its latest model/provider change
/// override the prefix values, so `model:`/`provider:` filters see the
/// conversation's current model even when it switched after the prefix.
fn scan_pi_model_provider_tail(
    path: &Path,
    prefix: (Option<String>, Option<String>),
) -> (Option<String>, Option<String>) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = File::open(path) else {
        return prefix;
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return prefix;
    };
    // Small transcripts are fully covered by the prefix scan already.
    let Some(start) = len.checked_sub(PI_STUB_TAIL_BYTES) else {
        return prefix;
    };
    if file.seek(SeekFrom::Start(start)).is_err() {
        return prefix;
    }
    let mut bytes = Vec::with_capacity(PI_STUB_TAIL_BYTES as usize);
    if file
        .take(PI_STUB_TAIL_BYTES)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return prefix;
    }
    let (mut model, mut provider_key) = prefix;
    for line in String::from_utf8_lossy(&bytes).lines() {
        let (line_model, line_provider) = pi_model_provider_from_line(&Ok(line.to_string()));
        provider_key = line_provider.or(provider_key);
        model = line_model.or(model);
    }
    (model, provider_key)
}

pub(super) fn load_pi_session_stub(path: &Path) -> Result<Option<SessionInfo>> {
    let file = File::open(path)?;
    let mut lines = BufReader::new(file).lines();
    let Some(first_line) = lines.next() else {
        return Ok(None);
    };
    let header: serde_json::Value = serde_json::from_str(&first_line?)?;
    if header.get("type").and_then(|v| v.as_str()) != Some("session") {
        return Ok(None);
    }

    let session_id = header
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if session_id.is_empty() {
        return Ok(None);
    }

    let created_at = header
        .get("timestamp")
        .and_then(|v| v.as_str())
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(chrono::Utc::now);
    let last_message_time = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .map(chrono::DateTime::<chrono::Utc>::from)
        .unwrap_or(created_at);
    let working_dir = header
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    // `model:`/`provider:` qualifiers must filter external sessions too, so
    // pull the model and provider out of the transcript instead of leaving
    // them None. Scan a bounded prefix plus a bounded tail: sessions can
    // switch models mid-run, the prefix covers the common early switches,
    // and the tail lets the latest switch override the prefix without reading
    // every line of a multi-MB transcript during the stub pass.
    let (model, provider_key) =
        scan_pi_model_provider_tail(path, scan_pi_model_provider(lines.by_ref()));

    let short_name = format!("pi {}", jcode_core::util::truncate_str(&session_id, 8));
    let title = format!(
        "Pi session {}",
        jcode_core::util::truncate_str(&session_id, 8)
    );
    let search_index = build_search_index(
        &format!("pi:{session_id}"),
        &short_name,
        &title,
        working_dir.as_deref(),
        None,
        &[],
    );

    Ok(Some(SessionInfo {
        id: format!("pi:{session_id}"),
        parent_id: None,
        short_name,
        icon: "π".to_string(),
        title,
        message_count: 0,
        user_message_count: 0,
        assistant_message_count: 0,
        created_at,
        last_message_time,
        last_active_at: Some(last_message_time),
        working_dir,
        model,
        provider_key,
        is_canary: false,
        is_debug: false,
        saved: false,
        save_label: None,
        status: SessionStatus::Closed,
        needs_catchup: false,
        estimated_tokens: 0,
        first_user_prompt: None,
        messages_preview: Vec::new(),
        search_index,
        server_name: None,
        server_icon: None,
        source: SessionSource::Pi,
        resume_target: ResumeTarget::PiSession {
            session_path: path.to_string_lossy().to_string(),
        },
        external_path: Some(path.to_string_lossy().to_string()),
        user_intention: None,
        todo_statuses: Vec::new(),
    }))
}

pub(super) fn load_pi_session_info(path: &Path) -> Result<Option<(SessionInfo, SourceBuckets)>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut lines = reader.lines();
    let Some(first_line) = lines.next() else {
        return Ok(None);
    };
    let header: serde_json::Value = serde_json::from_str(&first_line?)?;
    if header.get("type").and_then(|v| v.as_str()) != Some("session") {
        return Ok(None);
    }

    let session_id = header
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if session_id.is_empty() {
        return Ok(None);
    }

    let created_at = header
        .get("timestamp")
        .and_then(|v| v.as_str())
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(chrono::Utc::now);
    let working_dir = header
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut title: Option<String> = None;
    let mut model: Option<String> = None;
    let mut provider_key: Option<String> = Some("pi".to_string());
    let mut last_message_time = created_at;
    let mut user_message_count = 0usize;
    let mut assistant_message_count = 0usize;
    let mut message_count = 0usize;
    let mut preview = Vec::new();
    let mut search = SourceBuckets::default();

    for line in lines {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };

        if let Some(ts) = value
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
            .map(|dt| dt.with_timezone(&chrono::Utc))
        {
            last_message_time = ts;
        }

        match value.get("type").and_then(|v| v.as_str()) {
            Some("model_change") => {
                provider_key = value
                    .get("provider")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .or(provider_key);
                model = value
                    .get("modelId")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .or(model);
            }
            Some("message") => {
                let Some(message) = value.get("message") else {
                    continue;
                };
                let role = message
                    .get("role")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let text = extract_text_from_value(
                    message.get("content").unwrap_or(&serde_json::Value::Null),
                );
                if title.is_none() && role == "user" && !text.trim().is_empty() {
                    title = Some(truncate_title_text(&text, 72));
                }
                if model.is_none() {
                    model = message
                        .get("model")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                }
                message_count += 1;
                match role {
                    "user" => user_message_count += 1,
                    "assistant" => assistant_message_count += 1,
                    _ => {}
                }
                push_preview_message(&mut preview, role, text);
                classify_json_into(&mut search, message, message_role_source(role));
            }
            _ => {}
        }
    }

    if message_count == 0 {
        return Ok(None);
    }

    let short_name = format!("pi {}", jcode_core::util::truncate_str(&session_id, 8));
    let title = title.unwrap_or_else(|| {
        format!(
            "Pi session {}",
            jcode_core::util::truncate_str(&session_id, 8)
        )
    });
    let search_index = build_classified_search_index(
        &format!("pi:{session_id}"),
        &short_name,
        &title,
        working_dir.as_deref(),
        None,
        &search,
    );
    let first_user_prompt = preview
        .iter()
        .find(|msg| msg.role == "user" && !msg.content.trim().is_empty())
        .map(|msg| msg.content.clone());

    let session = SessionInfo {
        id: format!("pi:{session_id}"),
        parent_id: None,
        short_name,
        icon: "π".to_string(),
        title,
        message_count,
        user_message_count,
        assistant_message_count,
        created_at,
        last_message_time,
        last_active_at: Some(last_message_time),
        working_dir,
        model,
        provider_key,
        is_canary: false,
        is_debug: false,
        saved: false,
        save_label: None,
        status: SessionStatus::Closed,
        needs_catchup: false,
        estimated_tokens: 0,
        first_user_prompt,
        messages_preview: preview,
        search_index,
        server_name: None,
        server_icon: None,
        source: SessionSource::Pi,
        resume_target: ResumeTarget::PiSession {
            session_path: path.to_string_lossy().to_string(),
        },
        external_path: Some(path.to_string_lossy().to_string()),
        user_intention: None,
        todo_statuses: Vec::new(),
    };
    Ok(Some((session, search)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_scan_lets_a_late_model_change_override_the_prefix() {
        // A Pi conversation that switches models after the scanned prefix must
        // still expose its current model: `model:` filters hide the session
        // otherwise, and a hidden session can never be selected to recover.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("pi-model-switch.jsonl");
        let mut transcript = String::new();
        transcript.push_str(
            &serde_json::json!({"type": "session", "id": "model-switch", "cwd": "/tmp"})
                .to_string(),
        );
        transcript.push('\n');
        // More prefix lines than the stub scan reads, and enough bytes that the
        // final switch lands outside both the 200-line prefix and inside the
        // bounded tail: only the tail scan can see it.
        let filler = "x".repeat(240);
        for i in 0..300 {
            transcript.push_str(
                &serde_json::json!({"type": "message", "message": {"role": "user", "model": "old-model", "text": format!("{filler} {i}")}}).to_string(),
            );
            transcript.push('\n');
        }
        transcript.push_str(
            &serde_json::json!({"type": "model_change", "provider": "pi", "modelId": "new-model"})
                .to_string(),
        );
        transcript.push('\n');
        std::fs::write(&path, transcript).unwrap();
        let session = load_pi_session_stub(&path)
            .expect("parse pi stub")
            .expect("session header present");
        assert_eq!(session.model.as_deref(), Some("new-model"));
    }

    #[test]
    fn stub_scan_uses_prefix_model_when_the_tail_agrees() {
        // Small transcripts are fully covered by the prefix scan; the tail must
        // not disturb the prefix values.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("pi-small.jsonl");
        let mut transcript = String::new();
        transcript.push_str(
            &serde_json::json!({"type": "session", "id": "small", "cwd": "/tmp"}).to_string(),
        );
        transcript.push('\n');
        transcript.push_str(
            &serde_json::json!({"type": "model_change", "provider": "pi", "modelId": "only-model"})
                .to_string(),
        );
        transcript.push('\n');
        std::fs::write(&path, transcript).unwrap();
        let session = load_pi_session_stub(&path)
            .expect("parse pi stub")
            .expect("session header present");
        assert_eq!(session.model.as_deref(), Some("only-model"));
        assert_eq!(session.provider_key.as_deref(), Some("pi"));
    }
}
