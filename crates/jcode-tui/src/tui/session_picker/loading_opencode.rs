//! OpenCode session metadata loading.

use super::*;

pub(super) fn load_opencode_session_info(
    path: &Path,
) -> Result<Option<(SessionInfo, SourceBuckets)>> {
    let value: serde_json::Value = serde_json::from_reader(File::open(path)?)?;
    let session_id = value
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if session_id.is_empty() {
        return Ok(None);
    }

    let created_at = value
        .get("time")
        .and_then(|time| time.get("created"))
        .and_then(|v| v.as_i64())
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
        .unwrap_or_else(chrono::Utc::now);
    let last_message_time = value
        .get("time")
        .and_then(|time| time.get("updated"))
        .and_then(|v| v.as_i64())
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
        .unwrap_or(created_at);
    let working_dir = value
        .get("directory")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| truncate_title_text(s, 72))
        .unwrap_or_else(|| {
            format!(
                "OpenCode session {}",
                jcode_core::util::truncate_str(&session_id, 8)
            )
        });

    let messages_root = crate::storage::user_home_path(format!(
        ".local/share/opencode/storage/message/{}",
        session_id
    ))?;
    let parts_base = crate::storage::user_home_path(".local/share/opencode/storage/part")?;
    let mut preview = Vec::new();
    let mut search = SourceBuckets::default();
    let mut user_message_count = 0usize;
    let mut assistant_message_count = 0usize;
    let mut provider_key: Option<String> = Some("opencode".to_string());
    let mut model: Option<String> = None;

    if messages_root.exists() {
        for msg_path in collect_files_recursive(&messages_root, "json") {
            let Ok(msg_value) =
                serde_json::from_reader::<_, serde_json::Value>(File::open(&msg_path)?)
            else {
                continue;
            };
            let role = msg_value
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            // Modern OpenCode (Go storage) stores body text in part files keyed
            // by message id; fall back to the legacy inline summary.
            if let Some(id) = msg_value.get("id").and_then(|v| v.as_str()) {
                classify_opencode_parts(&mut search, &parts_base, id, message_role_source(role));
            }
            let text = msg_value
                .get("id")
                .and_then(|v| v.as_str())
                .map(|id| extract_opencode_part_preview(&parts_base, id))
                .filter(|text| !text.trim().is_empty())
                .or_else(|| msg_value.get("summary").map(extract_text_from_value))
                .unwrap_or_default();
            match role {
                "user" => user_message_count += 1,
                "assistant" => assistant_message_count += 1,
                _ => {}
            }
            if model.is_none() {
                model = msg_value
                    .get("modelID")
                    .or_else(|| msg_value.get("model").and_then(|m| m.get("modelID")))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
            if provider_key.is_none() {
                provider_key = msg_value
                    .get("providerID")
                    .or_else(|| msg_value.get("model").and_then(|m| m.get("providerID")))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
            push_preview_message(&mut preview, role, text);
        }
    }

    let message_count = user_message_count + assistant_message_count;
    if message_count == 0 {
        return Ok(None);
    }

    let short_name = format!(
        "opencode {}",
        jcode_core::util::truncate_str(&session_id, 8)
    );
    if search.is_empty() {
        for msg in &preview {
            search.push(
                message_role_source(&msg.role),
                &msg.content,
                SEARCH_CONTENT_BUDGET_BYTES,
            );
        }
    }
    let search_index = build_classified_search_index(
        &format!("opencode:{session_id}"),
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
        id: format!("opencode:{session_id}"),
        parent_id: None,
        short_name,
        icon: "◌".to_string(),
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
        source: SessionSource::OpenCode,
        resume_target: ResumeTarget::OpenCodeSession {
            session_id,
            session_path: path.to_string_lossy().to_string(),
        },
        external_path: Some(path.to_string_lossy().to_string()),
        user_intention: None,
        todo_statuses: Vec::new(),
    };
    Ok(Some((session, search)))
}

pub(super) fn load_external_opencode_sessions(scan_limit: usize) -> Vec<SessionInfo> {
    if scan_limit == 0 {
        return Vec::new();
    }
    let mut sessions = Vec::new();
    let mut legacy_db = None;
    if let Some(db) = crate::opencode_db::existing_db_path() {
        match crate::opencode_db::list_sessions(&db, scan_limit) {
            Ok(rows) => {
                sessions = rows
                    .into_iter()
                    .map(|row| opencode_db_session_info(&db, row, Vec::new()))
                    .collect();
                legacy_db = Some(db);
            }
            Err(error) => crate::logging::warn(&format!(
                "Cannot read OpenCode database {}: {error}",
                db.display()
            )),
        }
    }
    let legacy = load_legacy_opencode_sessions(scan_limit, legacy_db.as_deref());
    let seen: HashSet<_> = sessions.iter().map(|s| s.id.clone()).collect();
    sessions.extend(legacy.into_iter().filter(|s| !seen.contains(&s.id)));
    sessions.sort_by(|a, b| {
        b.last_message_time
            .cmp(&a.last_message_time)
            .then_with(|| a.id.cmp(&b.id))
    });
    sessions.truncate(scan_limit);
    sessions
}

pub(in super::super) fn load_opencode_external_preview(
    path: &Path,
    session_id: &str,
) -> Option<ExternalPreview> {
    if !crate::opencode_db::is_db_path(path) {
        let (session, search) = super::super::preview_result(
            load_opencode_session_info(path),
            "OpenCode JSON decode",
        )??;
        return Some(ExternalPreview {
            messages: session.messages_preview,
            search,
        });
    }
    let rows = super::super::preview_result(
        crate::opencode_db::load_preview_messages(path, session_id),
        "OpenCode database decode",
    )?;
    let mut messages = Vec::new();
    let mut search = SourceBuckets::default();
    for row in rows {
        search.push(
            message_role_source(&row.role),
            &row.text,
            SEARCH_CONTENT_BUDGET_BYTES,
        );
        push_preview_message(&mut messages, &row.role, row.text);
    }
    Some(ExternalPreview { messages, search })
}

fn opencode_db_session_info(
    db: &Path,
    row: crate::opencode_db::OpenCodeDbSession,
    preview: Vec<PreviewMessage>,
) -> SessionInfo {
    let session_id = row.id;
    let short_name = format!(
        "opencode {}",
        jcode_core::util::truncate_str(&session_id, 8)
    );
    let title = row
        .title
        .as_deref()
        .map(|s| truncate_title_text(s, 72))
        .unwrap_or_else(|| {
            format!(
                "OpenCode session {}",
                jcode_core::util::truncate_str(&session_id, 8)
            )
        });
    let search_index = build_search_index(
        &format!("opencode:{session_id}"),
        &short_name,
        &title,
        row.directory.as_deref(),
        None,
        &preview,
    );
    let first_user_prompt = preview
        .iter()
        .find(|msg| msg.role == "user" && !msg.content.trim().is_empty())
        .map(|msg| msg.content.clone());
    let db_path = db.to_string_lossy().to_string();
    SessionInfo {
        id: format!("opencode:{session_id}"),
        parent_id: None,
        short_name,
        icon: "◌".to_string(),
        title,
        message_count: row.message_count,
        user_message_count: 0,
        assistant_message_count: 0,
        created_at: row.created_at,
        last_message_time: row.updated_at,
        last_active_at: Some(row.updated_at),
        working_dir: row.directory,
        model: row.model_id,
        provider_key: Some(row.provider_id.unwrap_or_else(|| "opencode".to_string())),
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
        source: SessionSource::OpenCode,
        user_intention: None,
        todo_statuses: Vec::new(),
        resume_target: ResumeTarget::OpenCodeSession {
            session_id,
            session_path: db_path.clone(),
        },
        external_path: Some(db_path),
    }
}

fn load_legacy_opencode_sessions(scan_limit: usize, db: Option<&Path>) -> Vec<SessionInfo> {
    let Ok(root) = crate::storage::user_home_path(".local/share/opencode/storage/session") else {
        return Vec::new();
    };
    if !root.exists() {
        return Vec::new();
    }

    let Some(db) = db else {
        return load_opencode_stubs(collect_recent_files_recursive(&root, "json", scan_limit));
    };
    let mut sessions = Vec::new();
    let mut consume = |paths| {
        let mut batch = load_opencode_stubs(paths);
        let ids: Vec<_> = batch
            .iter()
            .filter_map(|s| s.id.strip_prefix("opencode:").map(str::to_owned))
            .collect();
        // Archived/child DB rows own their IDs too; filter before the candidate cap.
        match crate::opencode_db::session_ids_present(db, &ids) {
            Ok(present) => {
                batch.retain(|s| !present.contains(s.id.strip_prefix("opencode:").unwrap_or(&s.id)))
            }
            Err(error) => {
                crate::logging::warn(&format!("Cannot reconcile OpenCode JSON IDs: {error}"))
            }
        }
        sessions.extend(batch);
        sessions.sort_by(|a, b| {
            b.last_message_time
                .cmp(&a.last_message_time)
                .then_with(|| a.id.cmp(&b.id))
        });
        sessions.truncate(scan_limit);
    };
    let mut directories = vec![root];
    let mut paths = Vec::new();
    while let Some(dir) = directories.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                directories.push(path);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            {
                paths.push(path);
                if paths.len() == 500 {
                    consume(std::mem::take(&mut paths));
                }
            }
        }
    }
    if !paths.is_empty() {
        consume(paths);
    }
    sessions
}

fn load_opencode_stubs(paths: Vec<PathBuf>) -> Vec<SessionInfo> {
    parallel_map(paths, |path| match load_opencode_session_stub(&path) {
        Ok(session) => session,
        Err(error) => {
            crate::logging::debug(&format!(
                "Skipping OpenCode JSON {}: {error}",
                path.display()
            ));
            None
        }
    })
    .into_iter()
    .flatten()
    .collect()
}

fn load_opencode_session_stub(path: &Path) -> Result<Option<SessionInfo>> {
    let value: serde_json::Value = serde_json::from_reader(File::open(path)?)?;
    let session_id = value
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if session_id.is_empty() {
        return Ok(None);
    }

    let created_at = value
        .get("time")
        .and_then(|time| time.get("created"))
        .and_then(|v| v.as_i64())
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
        .unwrap_or_else(chrono::Utc::now);
    let last_message_time = value
        .get("time")
        .and_then(|time| time.get("updated"))
        .and_then(|v| v.as_i64())
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
        .unwrap_or(created_at);
    let working_dir = value
        .get("directory")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let short_name = format!(
        "opencode {}",
        jcode_core::util::truncate_str(&session_id, 8)
    );
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| truncate_title_text(s, 72))
        .unwrap_or_else(|| {
            format!(
                "OpenCode session {}",
                jcode_core::util::truncate_str(&session_id, 8)
            )
        });
    let search_index = build_search_index(
        &format!("opencode:{session_id}"),
        &short_name,
        &title,
        working_dir.as_deref(),
        None,
        &[],
    );

    Ok(Some(SessionInfo {
        id: format!("opencode:{session_id}"),
        parent_id: None,
        short_name,
        icon: "◌".to_string(),
        title,
        message_count: 0,
        user_message_count: 0,
        assistant_message_count: 0,
        created_at,
        last_message_time,
        last_active_at: Some(last_message_time),
        working_dir,
        model: None,
        provider_key: Some("opencode".to_string()),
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
        source: SessionSource::OpenCode,
        resume_target: ResumeTarget::OpenCodeSession {
            session_id,
            session_path: path.to_string_lossy().to_string(),
        },
        external_path: Some(path.to_string_lossy().to_string()),
        user_intention: None,
        todo_statuses: Vec::new(),
    }))
}
