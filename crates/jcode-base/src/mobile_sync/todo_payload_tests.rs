use super::*;
use crate::todo::TodoPlan;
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

fn body<'a>(todos: Option<&'a RawValue>) -> UploadBody<'a> {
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
    let payload = serde_json::to_value(body(Some(&json))).unwrap();
    assert_eq!(payload["todos"], serde_json::to_value(&items).unwrap());
    items.push(item(MAX_ITEMS));
    let json = encode(&items);
    assert!(json.is_none());
    assert!(
        serde_json::to_value(body(json.as_deref()))
            .unwrap()
            .get("todos")
            .is_none()
    );
    let json = encode(&[]).unwrap();
    assert_eq!(
        serde_json::to_value(body(Some(&json))).unwrap()["todos"],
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
fn huge_todos_keep_plan_or_current_group_title_without_sending_the_array() {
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
    let (title, json) = load(&session);
    assert_eq!(title.as_deref(), Some("current group"));
    assert!(json.is_none());
    storage::write_json_fast(
        &todo_file_path(home.path(), &session.id, TodoFile::Plan),
        &TodoPlan {
            title: Some("plan title".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let (title, json) = load(&session);
    assert_eq!(
        synced_session_title(&session, title.as_deref()),
        Some("plan title")
    );
    assert!(json.is_none());
    session.custom_title = Some("overridden".into());
    assert_eq!(
        synced_session_title(&session, title.as_deref()),
        Some("overridden")
    );
    std::fs::remove_file(path).unwrap();
    assert_eq!(load(&session).1.unwrap().get(), "[]");
}

#[test]
fn cap_includes_escaped_envelope_not_just_messages() {
    let oversized = "\0".repeat(MAX_UPLOAD_BYTES);
    let mut body = body(None);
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
                let (title, todos) = load(&session);
                (title, todos.map_or(0, |json| json.get().len()))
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
