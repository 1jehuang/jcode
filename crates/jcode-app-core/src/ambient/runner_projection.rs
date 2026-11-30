//! Purpose: Project ambient status and durable scheduled delivery receipts.
//! Invariants: Keep existing status keys and show terminal and uncertain receipts.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/runner_projection.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/runner.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/safety.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: chrono [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/ambient/runner_projection.rs
//! └── crates/jcode-app-core/src/ambient/runner.rs
use super::*;

impl AmbientRunnerHandle {
    pub async fn status_json(&self) -> String {
        let state = self.state().await;
        let running = self.is_running().await;
        let active_sessions = *self.inner.active_user_sessions.read().await;
        let mut value = serde_json::json!({
            "enabled": config().ambient.enabled,
            "status": match &state.status {
                AmbientStatus::Idle => "idle".to_string(),
                AmbientStatus::Running { detail } => format!("running: {}", detail),
                AmbientStatus::Scheduled { next_wake } => format!("scheduled (in {})", ambient::format_minutes_human((*next_wake - Utc::now()).num_minutes().max(0) as u32)),
                AmbientStatus::Paused { reason } => format!("paused: {}", reason),
                AmbientStatus::Disabled => "disabled".to_string(),
            },
            "loop_running": running, "total_cycles": state.total_cycles,
            "last_run": state.last_run.map(|t| t.to_rfc3339()),
            "last_summary": state.last_summary, "last_memories_modified": state.last_memories_modified,
            "last_compactions": state.last_compactions, "active_user_sessions": active_sessions,
        });
        let manager = AmbientManager::new().ok();
        let items = manager.as_ref().map(|m| m.queue().items()).unwrap_or(&[]);
        for (direct, prefix) in [
            (false, "queue"),
            (true, "reminder"),
            (true, "scheduled_task"),
        ] {
            let selected: Vec<_> = items
                .iter()
                .filter(|i| !direct || i.target.is_direct_delivery())
                .collect();
            let next = selected.iter().min_by_key(|i| i.scheduled_for);
            value[format!("{prefix}_count")] = selected.len().into();
            value[format!("next_{prefix}_preview")] = next
                .map(|i| i.task_description.as_deref().unwrap_or(&i.context))
                .into();
            value[format!("next_{prefix}_due")] = next.map(|i| i.scheduled_for.to_rfc3339()).into();
            value[format!("overdue_{prefix}_count")] = selected
                .iter()
                .filter(|i| i.scheduled_for <= Utc::now())
                .count()
                .into();
        }
        value.to_string()
    }

    pub async fn queue_json(&self) -> String {
        let result = (|| -> anyhow::Result<_> {
            let mut manager = AmbientManager::new()?;
            let entries: Vec<_> = manager.queue_mut().delivery_states()?.into_iter().map(|(item, state)| {
                let (kind, session, parent) = match &item.target {
                    ScheduleTarget::Ambient => ("ambient", None, None),
                    ScheduleTarget::Session { session_id } => ("session", Some(session_id), None),
                    ScheduleTarget::Spawn { parent_session_id } => ("spawn", None, Some(parent_session_id)),
                };
                serde_json::json!({
                    "id": item.id, "scheduled_for": item.scheduled_for.to_rfc3339(),
                    "context": item.context, "task_description": item.task_description,
                    "priority": format!("{:?}", item.priority), "created_at": item.created_at.to_rfc3339(),
                    "target_kind": kind, "target_session_id": session, "target_parent_session_id": parent,
                    "working_dir": item.working_dir, "relevant_files": item.relevant_files, "git_branch": item.git_branch,
                    "overdue": item.scheduled_for <= Utc::now(),
                    "overdue_seconds": (Utc::now() - item.scheduled_for).num_seconds().max(0),
                    "delivery": state,
                })
            }).collect();
            Ok(entries)
        })();
        match result {
            Ok(entries) => serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".into()),
            Err(error) => serde_json::json!({"error": error.to_string()}).to_string(),
        }
    }

    pub async fn log_json(&self) -> String {
        let transcripts_dir = match crate::storage::jcode_dir() {
            Ok(d) => d.join("ambient").join("transcripts"),
            Err(e) => return serde_json::json!({"error": e.to_string()}).to_string(),
        };
        let mut entries = Vec::new();
        if let Ok(dir) = std::fs::read_dir(&transcripts_dir) {
            let mut files: Vec<_> = dir.flatten().collect();
            files.sort_by_key(|entry| std::cmp::Reverse(entry.file_name()));
            files.truncate(20);
            for entry in files {
                if let Ok(content) = std::fs::read_to_string(entry.path())
                    && let Ok(transcript) =
                        serde_json::from_str::<crate::safety::AmbientTranscript>(&content)
                {
                    entries.push(serde_json::json!({
                        "session_id": transcript.session_id, "started_at": transcript.started_at.to_rfc3339(),
                        "ended_at": transcript.ended_at.map(|t| t.to_rfc3339()), "status": format!("{:?}", transcript.status),
                        "summary": transcript.summary, "memories_modified": transcript.memories_modified, "compactions": transcript.compactions,
                    }));
                }
            }
        }
        serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".into())
    }
}
