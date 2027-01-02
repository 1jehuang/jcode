//! Per-client decoded todo snapshots. Unchanged refreshes share parsed data,
//! while raw payload equality preserves invalidation without relying on hashes.
use std::{cell::RefCell, sync::Arc};

pub(super) type TodoState = (
    Vec<crate::todo::TodoItem>,
    crate::todo::TodoPlan,
    Vec<crate::todo::TodoGoal>,
    Vec<crate::tui::ui::TodoCardAgent>,
);

#[derive(Default)]
pub(crate) struct RemoteTodoCache {
    decoded: Option<DecodedTodos>,
    pub(in crate::tui::app) summary: Option<crate::tui::info_widget::TodosSummary>,
    /// Item rows for the Overview's closing list, built in the same decode
    /// pass as the summary so the two never disagree.
    pub(in crate::tui::app) items: Option<Vec<crate::tui::info_widget::TodoRow>>,
}

struct DecodedTodos {
    raw: String,
    state: Arc<TodoState>,
}

pub(super) fn load(cache: &RefCell<RemoteTodoCache>, raw: Option<&str>) -> Arc<TodoState> {
    if let Some(raw) = raw
        && let Some(cached) = cache.borrow().decoded.as_ref()
        && cached.raw == raw
    {
        return Arc::clone(&cached.state);
    }
    let parsed = raw.map(serde_json::from_str::<serde_json::Value>);
    let valid = parsed.as_ref().is_some_and(Result::is_ok);
    let payload = match parsed {
        Some(Ok(payload)) => payload,
        Some(Err(error)) => {
            crate::logging::debug(&format!("Invalid remote todo snapshot: {error}"));
            serde_json::Value::Null
        }
        // No remote snapshot yet is an ordinary empty state, not a parse error.
        None => serde_json::Value::Null,
    };
    let todos = super::visible_todos(
        serde_json::from_value(payload["todos"].clone()).unwrap_or_else(|error| {
            crate::logging::debug(&format!("Invalid remote todos: {error}"));
            Vec::new()
        }),
    );
    // Only explicit gateway status supplies liveness. A durable assignment is
    // still useful for its stable icon but never sufficient to start a spinner.
    let agents = payload
        .get("workers")
        .and_then(|v| v.as_object())
        .into_iter()
        .flatten()
        .filter(|(id, _)| {
            id.starts_with("gateway-swarm:::")
                && todos
                    .iter()
                    .any(|t| t.assigned_to.as_deref() == Some(id.as_str()))
        })
        .filter_map(|(id, status)| {
            let status = status.as_str()?;
            let (status, activity) = if let Some(intent) = status.strip_prefix("running:") {
                let activity = intent
                    .lines()
                    .next()
                    .map(str::trim)
                    .filter(|note| !note.is_empty() && !note.chars().any(char::is_control))
                    .unwrap_or("Running");
                ("running", activity)
            } else {
                let label = match status {
                    "running" => "Running",
                    "failed" => "Failed",
                    "stopped" => "Stopped",
                    "completed" => "Worker finished",
                    _ => return None,
                };
                (status, label)
            };
            // The lifecycle map remains authoritative. Neither a stale sample
            // nor a persisted assignment can resurrect a stopped spinner.
            let live_status = (status == "running")
                .then(|| payload.get("worker_live")?.get(id))
                .flatten()
                .and_then(|value| {
                    match serde_json::from_value::<crate::protocol::SwarmLiveStatus>(value.clone())
                    {
                        Ok(live) => Some(live),
                        Err(error) => {
                            crate::logging::debug(&format!(
                                "Invalid remote worker status: {error}"
                            ));
                            None
                        }
                    }
                })
                .filter(|live| {
                    matches!(
                        live.phase.as_str(),
                        "sending"
                            | "connecting"
                            | "thinking"
                            | "streaming"
                            | "running_tool"
                            | "running"
                    )
                });
            Some(crate::tui::ui::TodoCardAgent {
                session_id: id.clone(),
                status: status.to_owned(),
                activity: Some(activity.to_owned()),
                live_status,
                ..Default::default()
            })
        })
        .collect();
    let state = Arc::new((
        todos,
        serde_json::from_value(payload["plan"].clone()).unwrap_or_else(|error| {
            crate::logging::debug(&format!("Invalid remote todo plan: {error}"));
            crate::todo::TodoPlan::default()
        }),
        serde_json::from_value(payload["goals"].clone()).unwrap_or_else(|error| {
            crate::logging::debug(&format!("Invalid remote todo goals: {error}"));
            Vec::new()
        }),
        agents,
    ));
    // One snapshot per client, capped so an unusually large history does not
    // become a second retained transcript. Invalid JSON keeps existing logging.
    let decoded = raw
        .filter(|raw| valid && raw.len() <= 256 * 1024)
        .map(|raw| DecodedTodos {
            raw: raw.to_owned(),
            state: Arc::clone(&state),
        });
    *cache.borrow_mut() = RemoteTodoCache {
        decoded,
        summary: summarize_todos(&state.0),
        items: Some(
            state
                .0
                .iter()
                .map(|todo| crate::tui::info_widget::TodoRow {
                    content: todo.content.clone(),
                    status: todo.status.clone(),
                    blocked: todo.status != "completed" && !todo.blocked_by.is_empty(),
                })
                .collect(),
        ),
    };
    state
}

pub(super) fn summarize_todos(
    todos: &[crate::todo::TodoItem],
) -> Option<crate::tui::info_widget::TodosSummary> {
    if todos.is_empty() {
        return None;
    }
    Some(crate::tui::info_widget::TodosSummary {
        total: todos.len(),
        completed: todos
            .iter()
            .filter(|todo| todo.status == "completed")
            .count(),
        in_progress: todos
            .iter()
            .filter(|todo| todo.status == "in_progress")
            .count(),
        pending: todos.iter().filter(|todo| todo.status == "pending").count(),
        blocked: todos
            .iter()
            .filter(|todo| todo.status != "completed" && !todo.blocked_by.is_empty())
            .count(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload(intent: &str) -> String {
        json!({"todos":[{"id":"t1", "content":"keep task details", "status":"pending", "priority":"high"}], "plan":{"user_intention":intent, "understands_user_intent":"clear"}, "goals":[]}).to_string()
    }

    #[test]
    fn live_list_filters_cancelled_without_rewriting_source_snapshot() {
        let cache = RefCell::default();
        let raw = json!({"todos":[
            {"id":"a","content":"Retired","status":"cancelled","priority":"low"},
            {"id":"b","content":"Finished","status":"completed","priority":"low"}
        ]})
        .to_string();
        let state = load(&cache, Some(&raw));
        assert_eq!(state.0.len(), 1);
        assert_eq!(state.0[0].id, "b");
        assert_eq!(cache.borrow().decoded.as_ref().unwrap().raw, raw);
    }

    #[test]
    fn unchanged_snapshots_share_decoding_and_equal_length_edits_invalidate() {
        let cache = RefCell::default();
        let first = load(&cache, Some(&payload("first")));
        assert_eq!(first.0.len(), 1);
        assert_eq!(first.0[0].content, "keep task details");
        let unchanged = load(&cache, Some(&payload("first")));
        assert!(Arc::ptr_eq(&first, &unchanged));
        let changed = load(&cache, Some(&payload("other")));
        assert!(!Arc::ptr_eq(&first, &changed));
        assert_eq!(changed.1.user_intention.as_deref(), Some("other"));
        assert_eq!(first.1.user_intention.as_deref(), Some("first"));
        let missing = load(&cache, None);
        assert!(missing.0.is_empty());
        assert!(cache.borrow().decoded.is_none());
    }

    #[test]
    fn malformed_fields_still_default_independently_and_cache_is_bounded() {
        let cache = RefCell::default();
        let raw = json!({"todos":false, "goals":"bad", "plan":{"user_intention":"keep valid plan", "understands_user_intent":"clear"}}).to_string();
        let state = load(&cache, Some(&raw));
        assert!(state.0.is_empty());
        assert!(state.2.is_empty());
        assert_eq!(state.1.user_intention.as_deref(), Some("keep valid plan"));
        let invalid = load(&cache, Some("{"));
        assert!(invalid.0.is_empty());
        assert!(cache.borrow().decoded.is_none());
        let _ = load(&cache, Some(&payload(&"x".repeat(256 * 1024))));
        assert!(cache.borrow().decoded.is_none());
    }

    #[test]
    #[ignore = "comparative unchanged remote todo decoding benchmark"]
    fn benchmark_unchanged_remote_todo_decoding() {
        use std::{hint::black_box, time::Instant};
        let raw = payload(&"representative todo plan details ".repeat(1024));
        let cache = RefCell::default();
        let _ = load(&cache, Some(&raw));
        let start = Instant::now();
        for _ in 0..100 {
            black_box(load(&RefCell::default(), black_box(Some(raw.as_str()))));
        }
        let uncached = start.elapsed();
        let start = Instant::now();
        for _ in 0..100 {
            black_box(load(&cache, black_box(Some(raw.as_str()))));
        }
        let cached = start.elapsed();
        eprintln!(
            "unchanged remote todo decoding: uncached={uncached:?} cached={cached:?} ratio={:.2}x",
            uncached.as_secs_f64() / cached.as_secs_f64()
        );
    }
}
