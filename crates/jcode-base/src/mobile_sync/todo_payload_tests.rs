use super::*;
use crate::todo::load_todos;
use jcode_env::EnvVarGuard;

fn item(n: usize) -> TodoItem {
    TodoItem {
        content: format!("test task {n}"),
        status: "pending".into(),
        priority: "high".into(),
        id: format!("id-{n}"),
        ..Default::default()
    }
}

fn body(todos: Option<&Snapshot>) -> UploadBody<'_> {
    UploadBody {
        title: None,
        source: "local",
        host: None,
        cwd: None,
        model: None,
        created_at: String::new(),
        updated_at: String::new(),
        transcript_bytes: None,
        edit_stats: None,
        todos,
        messages: &[],
    }
}

#[test]
fn todo_limits_include_json_escaping_utf16_and_distinguish_omit_from_clear() {
    let mut items: Vec<_> = (0..MAX_ITEMS).map(item).collect();
    let json = encode(&items).unwrap();
    let payload = serde_json::to_value(body(Some(&Snapshot {
        todos: Some(json),
        ..Default::default()
    })))
    .unwrap();
    assert_eq!(payload["todos"], serde_json::to_value(&items).unwrap());
    items.push(item(MAX_ITEMS));
    let json = encode(&items);
    assert!(json.is_none());
    assert!(
        serde_json::to_value(body(None))
            .unwrap()
            .get("todos")
            .is_none()
    );
    let json = encode(&[]).unwrap();
    assert_eq!(
        serde_json::to_value(body(Some(&Snapshot {
            todos: Some(json),
            ..Default::default()
        })))
        .unwrap()["todos"],
        serde_json::json!([])
    );

    let mut items = [item(0)];
    items[0].content = "🦀\n\"\u{0}".repeat(100);
    let units = serde_json::to_string(&items)
        .unwrap()
        .encode_utf16()
        .count();
    items[0]
        .content
        .push_str(&"界".repeat(MAX_JSON_UNITS - units));
    let json = encode(&items).unwrap();
    assert_eq!(json.get().encode_utf16().count(), MAX_JSON_UNITS);
    assert!(json.get().len() > MAX_JSON_UNITS);
    items[0].content.push('a');
    assert!(encode(&items).is_none());
}

#[test]
fn huge_todos_keep_plan_or_current_group_title_and_actual_open_work() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let mut session = Session::create_with_id("todo-sync".into(), None, None);
    let mut todos = vec![item(0); MAX_ITEMS + 1];
    todos[0].status = "in_progress".into();
    todos[0].details = Some("x".repeat(MAX_UPLOAD_BYTES));
    todos[0].group = Some("current group".into());
    let path = todo_file_path(home.path(), &session.id, TodoFile::Todos);
    storage::write_json_fast(&path, &todos).unwrap();
    let snapshot = load(&session);
    assert_eq!(snapshot.title.as_deref(), Some("current group"));
    assert!(Arc::ptr_eq(&snapshot, &load(&session)));
    let payload = serde_json::to_value(body(Some(&snapshot))).unwrap();
    assert_eq!(
        payload["todo_progress"],
        serde_json::json!({"done":0, "total":201})
    );
    assert_eq!(payload["todos"][0]["group"], "current group");
    assert!(payload["todos"][0].get("details").is_none());
    storage::write_json_fast(
        &todo_file_path(home.path(), &session.id, TodoFile::Plan),
        &TodoPlan {
            title: Some("plan title".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let updated = load(&session);
    assert!(!Arc::ptr_eq(&snapshot, &updated));
    assert_eq!(
        synced_session_title(&session, updated.title.as_deref()),
        Some("plan title")
    );
    assert_eq!(
        updated.todo_plan.as_ref().unwrap().title.as_deref(),
        Some("plan title")
    );
    session.custom_title = Some("overridden".into());
    assert_eq!(
        synced_session_title(&session, updated.title.as_deref()),
        Some("overridden")
    );
    std::fs::remove_file(path).unwrap();
    assert_eq!(load(&session).todos.as_ref().unwrap().get(), "[]");
}

fn wire(session: &Session) -> serde_json::Value {
    serde_json::from_slice(&upload_bytes(&body(Some(&load(session)))).unwrap()).unwrap()
}

#[test]
fn large_plan_syncs_all_open_lanes_and_intent_without_mutating_the_store() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let session = Session::create_with_id("todo-large".into(), None, None);
    let path = todo_file_path(home.path(), &session.id, TodoFile::Todos);
    let mut items: Vec<_> = (0..5027).map(item).collect();
    for (i, t) in items.iter_mut().enumerate() {
        t.status = match i {
            0..5005 => "completed",
            5005..5014 => "pending",
            _ => "in_progress",
        }
        .into();
        t.stage = Some(1 + (i % 4) as u32);
        t.group = Some(format!("lane {}", i % 7));
        t.assigned_to = Some(format!("worker-{}", i % 7));
        t.details = Some("verbose assignment ".repeat(50));
    }
    storage::write_json_fast(&path, &items).unwrap();
    let plan = serde_json::json!({"title":"Sync work", "user_intention":"See active work", "understands_user_intent":"clear"});
    storage::write_json_fast(
        &todo_file_path(home.path(), &session.id, TodoFile::Plan),
        &plan,
    )
    .unwrap();
    let value = wire(&session);
    assert_eq!(value["todo_plan"], plan);
    assert_eq!(
        value["todo_progress"],
        serde_json::json!({"done":5005,"total":5027})
    );
    let rows = value["todos"].as_array().unwrap();
    assert_eq!(rows.len(), 22);
    for (row, source) in rows
        .iter()
        .zip(items[5014..].iter().chain(&items[5005..5014]))
    {
        let mut expected = source.clone();
        expected.details = None;
        assert_eq!(row, &serde_json::to_value(expected).unwrap());
    }
    assert_eq!(load_todos(&session.id).unwrap(), items);
    // A rewrite of the same length must invalidate a cached snapshot.
    items[0].status = "cancelled".into();
    storage::write_json_fast(&path, &items).unwrap();
    assert_eq!(
        wire(&session)["todo_progress"],
        serde_json::json!({"done":5004,"total":5026})
    );
}

#[test]
fn oversized_windows_prioritize_active_then_auth_and_report_completed_tail() {
    let mut items: Vec<_> = (0..400).map(item).collect();
    items[398].requires_user_auth = Some(TodoUserAuth {
        reason: "Sign in".into(),
    });
    items[399].status = "in_progress".into();
    let (json, progress) = project(&items, 0);
    assert_eq!(progress.unwrap().total, 400);
    let rows: Vec<TodoItem> = serde_json::from_str(json.unwrap().get()).unwrap();
    assert_eq!(rows.len(), MAX_ITEMS);
    assert_eq!(
        rows[..3],
        [items[399].clone(), items[398].clone(), items[0].clone()]
    );
    for t in &mut items {
        t.status = "completed".into();
    }
    items[398].status = "canceled".into();
    items[399].status = "cancelled".into();
    let (json, progress) = project(&items, 0);
    let progress = progress.unwrap();
    assert_eq!((progress.done, progress.total), (398, 398));
    let rows: Vec<TodoItem> = serde_json::from_str(json.unwrap().get()).unwrap();
    assert_eq!(rows, items[390..398]);
}

#[test]
fn oversized_details_preserve_small_lists_and_malformed_files_never_clear() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let session = Session::create_with_id("todo-errors".into(), None, None);
    let path = todo_file_path(home.path(), &session.id, TodoFile::Todos);
    let plan_path = todo_file_path(home.path(), &session.id, TodoFile::Plan);
    let empty = wire(&session);
    assert_eq!(empty["todos"], serde_json::json!([]));
    assert_eq!(empty["todo_plan"], serde_json::json!({}));
    assert!(empty.get("todo_progress").is_none());
    let mut tasks = [item(0), item(1)];
    tasks[0].status = "completed".into();
    tasks[1].details = Some("retain small details".into());
    storage::write_json_fast(&path, &tasks).unwrap();
    let regular = wire(&session);
    assert_eq!(regular["todos"], serde_json::to_value(&tasks).unwrap());
    assert!(regular.get("todo_progress").is_none());
    tasks[1].details = Some("\n".repeat(MAX_JSON_UNITS));
    storage::write_json_fast(&path, &tasks).unwrap();
    std::fs::write(&plan_path, b"{").unwrap();
    let reduced = wire(&session);
    tasks[1].details = None;
    assert_eq!(reduced["todos"], serde_json::to_value(&tasks).unwrap());
    assert_eq!(
        reduced["todo_progress"],
        serde_json::json!({"done":1,"total":2})
    );
    assert!(reduced.get("todo_plan").is_none());
    std::fs::write(&path, b"[{}").unwrap();
    std::fs::write(&plan_path, br#"{"title":"still valid"}"#).unwrap();
    let corrupt = wire(&session);
    assert!(corrupt.get("todos").is_none());
    assert!(corrupt.get("todo_progress").is_none());
    assert_eq!(corrupt["todo_plan"]["title"], "still valid");
}

#[test]
fn escaped_task_and_plan_fields_are_bounded_independently() {
    let text = "🦀\n\"\0\\界".repeat(1000);
    let mut t = item(0);
    t.content = text.clone();
    t.group = Some(text.clone());
    t.assigned_to = Some(text.clone());
    t.id = text.clone();
    t.requires_user_auth = Some(TodoUserAuth {
        reason: text.clone(),
    });
    let (todos, todo_progress) = project(&vec![t; 201], 0);
    let snapshot = Snapshot {
        todo_plan: Some(compact_plan(TodoPlan {
            title: Some(text.clone()),
            user_intention: Some(text),
            understands_user_intent: Some(crate::todo::IntentUnderstanding::Clear),
            ..Default::default()
        })),
        todos,
        todo_progress,
        ..Default::default()
    };
    let value: serde_json::Value =
        serde_json::from_slice(&upload_bytes(&body(Some(&snapshot))).unwrap()).unwrap();
    assert!(value["todos"].as_array().unwrap().len() > 1);
    assert!(value["todos"].to_string().encode_utf16().count() <= MAX_JSON_UNITS);
    assert!(value["todo_plan"].to_string().encode_utf16().count() <= MAX_PLAN_UNITS);
    assert_eq!(value["todo_progress"]["total"], 201);
}

#[test]
fn cap_includes_escaped_envelope_not_just_messages() {
    let oversized = "\0".repeat(MAX_UPLOAD_BYTES);
    let mut t = item(0);
    t.content = "界".repeat(MAX_JSON_UNITS - 128);
    let snapshot = Snapshot {
        todos: encode(&[t]),
        todo_plan: Some(compact_plan(TodoPlan {
            title: Some("界".repeat(512)),
            user_intention: Some("界".repeat(MAX_PLAN_UNITS)),
            ..Default::default()
        })),
        ..Default::default()
    };
    assert!(snapshot.todos.is_some());
    let mut body = body(Some(&snapshot));
    body.title = Some(&oversized);
    assert!(upload_bytes(&body).is_err());
    let bounded = bounded_metadata(&oversized);
    body.title = Some(bounded);
    body.host = Some(bounded.into());
    body.cwd = Some(bounded);
    body.model = Some(bounded);
    let messages = [WireMessage {
        seq: 0,
        role: "assistant",
        text: "x".repeat(3 * 1024 * 1024),
        display_text: None,
        tool_calls: vec![],
        tool_results: vec![],
        images: vec![],
        created_at: None,
    }];
    body.messages = &messages;
    assert!(upload_bytes(&body).unwrap().len() <= MAX_UPLOAD_BYTES);
    let utf8 = "a".repeat(MAX_METADATA_FIELD_BYTES - 1) + "🦀";
    assert_eq!(bounded_metadata(&utf8).len(), MAX_METADATA_FIELD_BYTES - 1);
}

#[test]
#[ignore = "paired synthetic todo loading and payload benchmark"]
fn benchmark_large_todo_payload() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let session = Session::create_with_id("todo-bench".into(), None, None);
    let mut todos: Vec<_> = (0..3925).map(item).collect();
    for todo in &mut todos {
        todo.details = Some("synthetic assignment ".repeat(50));
    }
    storage::write_json_fast(
        &todo_file_path(home.path(), &session.id, TodoFile::Todos),
        &todos,
    )
    .unwrap();
    storage::write_json_fast(
        &todo_file_path(home.path(), &session.id, TodoFile::Plan),
        &TodoPlan {
            title: Some("benchmark".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let mut times = [Vec::new(), Vec::new()];
    for pair in 0..7 {
        for mode in [pair % 2, (pair + 1) % 2] {
            let start = Instant::now();
            let (title, bytes) = if mode == 0 {
                let title = crate::todo::load_session_title(&session.id);
                let todos = load_todos(&session.id).unwrap();
                (title, serde_json::to_vec(&todos).unwrap().len())
            } else {
                let payload = load(&session);
                (
                    payload.title.clone(),
                    payload.todos.as_ref().map_or(0, |json| json.get().len()),
                )
            };
            times[mode].push(start.elapsed().as_micros());
            assert_eq!(title.as_deref(), Some("benchmark"));
            if pair == 0 {
                eprintln!("mode={mode} todo_bytes={bytes}");
            }
        }
    }
    for samples in &mut times {
        samples.sort_unstable();
    }
    eprintln!(
        "3,925 synthetic todos paired median us: old={} new={}",
        times[0][3], times[1][3]
    );
}
