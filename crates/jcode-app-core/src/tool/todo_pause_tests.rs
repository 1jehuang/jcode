//! Item pauses (`waiting_on`, `requires_user_auth`) and the goal-level
//! `cannot_complete` declaration. Items have no block of their own.
use super::*;

struct HomeGuard(Option<std::ffi::OsString>);
impl Drop for HomeGuard {
    fn drop(&mut self) {
        if let Some(old) = self.0.take() {
            crate::env::set_var("JCODE_HOME", old);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
    }
}

const SESSION: &str = "todo-pause-tool";

fn context() -> ToolContext {
    ToolContext {
        session_id: SESSION.into(),
        message_id: "test".into(),
        tool_call_id: "test".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: super::super::ToolExecutionMode::Direct,
    }
}

fn item(extra: Value) -> Value {
    let mut item = json!({
        "id":"a", "content":"Deploy", "status":"pending", "priority":"high",
        "phase":1, "lane":"release"
    });
    for (key, value) in extra.as_object().unwrap() {
        item[key] = value.clone();
    }
    item
}

#[tokio::test]
async fn completion_requires_review_and_only_promotes_in_scope_directions() {
    let _lock = crate::storage::lock_test_env();
    let _home = HomeGuard(jcode_env::var_os("JCODE_HOME"));
    let dir = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", dir.path());
    let tool = TodoTool::new();
    tool.execute(json!({"add":[item(json!({}))]}), context())
        .await
        .unwrap();
    let completion = json!({"update":[{"name":"Deploy", "status":"completed"}]});
    assert!(
        tool.execute(completion.clone(), context())
            .await
            .unwrap_err()
            .to_string()
            .contains("future_work")
    );
    for invalid in [
        json!(null),
        json!([{"name":"x", "relevance":"high"}]),
        json!([{"name":"   ","relevance":"necessary"}]),
        json!([{"name":"Test","relevance":"requested"},{"name":" test ","relevance":"optional"}]),
    ] {
        let mut input = completion.clone();
        input["future_work"] = invalid;
        assert!(tool.execute(input, context()).await.is_err());
    }
    assert_eq!(load_todos(SESSION).unwrap()[0].status, "pending");
    let mut input = completion;
    let logs = "Review rollout logs";
    let metrics = "Compare error rates";
    input["future_work"] = json!([
        {"name":"Check readback", "relevance":"requested"},
        {"name":"Verify handoff", "relevance":"necessary"},
        {"name":logs, "relevance":"related"},
        {"name":metrics, "relevance":"related"},
        {"name":"Polish charts", "relevance":"optional"}
    ]);
    let output = tool.execute(input, context()).await.unwrap();
    assert!(output.output.contains("Continue now"));
    assert!(output.output.contains("[requested] Check readback"));
    assert!(output.output.contains("[necessary] Verify handoff"));
    let reminder = output.output.to_ascii_lowercase();
    assert!(reminder.contains("balance") && reminder.contains("swarm workers"));
    let todos = load_todos(SESSION).unwrap();
    assert_eq!(todos.len(), 3);
    assert!(
        todos[1..]
            .iter()
            .all(|t| t.status == "pending" && t.stage == Some(2))
    );
    let mut policy = crate::todo::FollowUpPolicy::new(true);
    let mut snapshot = crate::todo::TodoSnapshot {
        todos,
        plan: load_plan(SESSION).unwrap(),
        ..Default::default()
    };
    let poke = policy.decide_after_turn(&snapshot, true).follow_up.unwrap();
    assert_eq!(poke.kind, crate::todo::FollowUpKind::IncompleteTodos);
    assert!(poke.message.contains("Check readback") && poke.message.contains("Verify handoff"));
    assert!(!poke.message.contains("Polish charts"));
    tool.execute(
        json!({"update":[{"name":"Check readback", "status":"completed"}]}),
        context(),
    )
    .await
    .unwrap();
    tool.execute(json!({"update":[{"name":"Verify handoff", "status":"completed"}],
        "plan":{"title":"Release"},"future_work":[{"name":"CHECK  readback", "relevance":"necessary"}]}), context()).await.unwrap();
    snapshot.todos = load_todos(SESSION).unwrap();
    snapshot.plan = load_plan(SESSION).unwrap();
    assert_eq!(snapshot.todos.len(), 3);
    assert_eq!(snapshot.plan.future_work.len(), 5);
    let review = policy.decide_after_turn(&snapshot, true).follow_up.unwrap();
    assert_eq!(review.kind, crate::todo::FollowUpKind::RelatedDirections);
    let prompt = review.message.to_ascii_lowercase();
    for instruction in [
        "todo tool's add",
        "every",
        "complete",
        "balance",
        "swarm workers",
    ] {
        assert!(
            prompt.contains(instruction),
            "missing {instruction}: {prompt}"
        );
    }
    assert!(review.message.contains(logs) && review.message.contains(metrics));
    assert!(!review.message.contains("Polish charts"));
    // The model finds both checks in scope and adds them by name in parallel lanes.
    tool.execute(
        json!({"add":[{
            "name":logs, "phase":3, "lane":"logs",
            "priority":"high", "status":"pending", "confidence":"plausible"
        }, {
            "name":metrics, "phase":3, "lane":"metrics",
            "priority":"high", "status":"pending", "confidence":"plausible"
        }]}),
        context(),
    )
    .await
    .unwrap();
    snapshot.todos = load_todos(SESSION).unwrap();
    snapshot.plan = load_plan(SESSION).unwrap();
    assert_eq!(snapshot.todos.len(), 5);
    let poke = policy.decide(&snapshot).follow_up.unwrap();
    assert_eq!(poke.kind, crate::todo::FollowUpKind::IncompleteTodos);
    for name in [logs, metrics] {
        assert!(poke.message.contains(name));
        let direction = snapshot
            .plan
            .future_work
            .iter()
            .find(|d| d.name == name)
            .unwrap();
        assert_eq!(direction.relevance, crate::todo::IntentRelevance::Related);
        assert_eq!(direction.promoted_in, Some(2));
    }
    assert!(!poke.message.contains("Polish charts"));
    let directions = snapshot.plan.future_work;
    tool.execute(
        json!({"update":[
            {"name":logs, "status":"completed"},
            {"name":metrics, "status":"completed"}
        ], "future_work":[]}),
        context(),
    )
    .await
    .unwrap();
    snapshot.todos = load_todos(SESSION).unwrap();
    snapshot.plan = load_plan(SESSION).unwrap();
    assert_eq!(snapshot.todos.len(), 5);
    assert!(
        snapshot
            .todos
            .iter()
            .all(|t| t.status == "completed" && t.content != "Polish charts")
    );
    assert_eq!(snapshot.plan.future_work, directions);
    let note = snapshot
        .plan
        .future_work
        .iter()
        .find(|d| d.name == "Polish charts")
        .unwrap();
    assert_eq!(note.relevance, crate::todo::IntentRelevance::Optional);
    assert_eq!(note.promoted_in, None);
    assert!(
        policy
            .decide_after_turn(&snapshot, true)
            .follow_up
            .is_none()
    );
    tool.execute(json!({"phases":[]}), context()).await.unwrap();
    assert!(load_plan(SESSION).unwrap().future_work.is_empty());
}

#[tokio::test]
async fn requires_user_auth_validates_updates_clears_and_ends_with_the_todo() {
    let _lock = crate::storage::lock_test_env();
    let _home = HomeGuard(jcode_env::var_os("JCODE_HOME"));
    let dir = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", dir.path());
    let tool = TodoTool::new();
    let auth = json!({"reason":"Log in to the deploy dashboard"});
    tool.execute(json!({"add":[item(json!({}))]}), context())
        .await
        .unwrap();
    for bad in [json!({"reason":""}), json!({"reason":" \t\n"}), json!({})] {
        assert!(
            tool.execute(
                json!({"update":[{"id":"a", "requires_user_auth":bad}]}),
                context()
            )
            .await
            .is_err()
        );
        assert!(load_todos(SESSION).unwrap()[0].requires_user_auth.is_none());
    }
    tool.execute(
        json!({"update":[{"id":"a", "requires_user_auth":auth}]}),
        context(),
    )
    .await
    .unwrap();
    let stored = load_todos(SESSION).unwrap();
    assert!(crate::todo::todo_requires_user_auth(&stored[0]));
    assert_eq!(stored[0].status, "pending");
    tool.execute(
        json!({"update":[{"id":"a", "requires_user_auth":null}]}),
        context(),
    )
    .await
    .unwrap();
    assert!(load_todos(SESSION).unwrap()[0].requires_user_auth.is_none());
    tool.execute(
        json!({"update":[{"id":"a", "status":"pending", "requires_user_auth":auth}]}),
        context(),
    )
    .await
    .unwrap();
    tool.execute(
        json!({"update":[{"id":"a", "status":"completed"}], "future_work": []}),
        context(),
    )
    .await
    .unwrap();
    assert!(load_todos(SESSION).unwrap()[0].requires_user_auth.is_none());
}

#[tokio::test]
async fn cancel_archives_original_only_after_all_edits_and_dependencies_validate() {
    let _lock = crate::storage::lock_test_env();
    let _home = HomeGuard(jcode_env::var_os("JCODE_HOME"));
    let dir = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", dir.path());
    let tool = TodoTool::new();
    let initial = json!({"todos":[item(json!({})), {"id":"b","content":"Test","phase":2,"lane":"test","lane_after":["a"],"status":"pending","priority":"high"}]});
    tool.execute(initial, context()).await.unwrap();
    let original = load_todos(SESSION).unwrap();
    let cancel = json!([{"name":"Deploy","reason":" Superseded "}]);
    for invalid in [
        json!({"cancel":cancel}),
        json!({"cancel":[{"name":"Test","reason":" "}]}),
        json!({"cancel":[{"name":"Test","reason":"obsolete"},{"name":"Missing","reason":"obsolete"}]}),
        json!({"update":[{"name":"Test","status":"canceled"}]}),
    ] {
        assert!(tool.execute(invalid, context()).await.is_err());
        assert_eq!(load_todos(SESSION).unwrap(), original);
        assert!(
            crate::todo::store::load_cancellations(dir.path(), SESSION)
                .unwrap()
                .is_empty()
        );
    }
    tool.execute(
        json!({"update":[{"name":"Test","lane_dependencies":null}], "cancel":cancel}),
        context(),
    )
    .await
    .unwrap();
    let remaining = load_todos(SESSION).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].content, "Test");
    assert!(remaining[0].lane_after.is_none());
    let history = crate::todo::store::load_cancellations(dir.path(), SESSION).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].todo, original[0]);
    assert_eq!(history[0].reason, "Superseded");
}

#[test]
fn waiting_on_accepts_object_or_list_and_keeps_the_reason_with_its_ids() {
    let initial = json!([item(
        json!({"waiting_on":["old"], "waiting_reason":"old reason"})
    )]);
    let patched = |waiting_on: Value| {
        let input = apply_todo_patch(
            json!({"update":[{"id":"a", "waiting_on":waiting_on}]}),
            || initial.clone(),
        )
        .unwrap();
        parse_todo_input(input).unwrap().todos.unwrap().remove(0)
    };
    let todo = patched(json!({"ids":["build"], "reason":" Benchmark still running "}));
    assert_eq!(todo.waiting_on, vec!["build"]);
    assert_eq!(
        todo.waiting_reason.as_deref(),
        Some("Benchmark still running")
    );
    // Providers sometimes stringify nested objects.
    let todo = patched(json!(r#"{"ids":["build"],"reason":"Worker reports back"}"#));
    assert_eq!(todo.waiting_on, vec!["build"]);
    assert_eq!(todo.waiting_reason.as_deref(), Some("Worker reports back"));
    // A bare list is still accepted, and replacing the IDs drops the old reason.
    let todo = patched(json!(["new"]));
    assert_eq!(todo.waiting_on, vec!["new"]);
    assert_eq!(todo.waiting_reason, None);
    for cleared in [
        Value::Null,
        json!([]),
        json!({"ids":[], "reason":"nothing"}),
    ] {
        let todo = patched(cleared);
        assert!(todo.waiting_on.is_empty());
    }
    // An unrelated edit leaves the stored wait alone.
    let input = apply_todo_patch(json!({"update":[{"id":"a", "priority":"low"}]}), || {
        initial.clone()
    })
    .unwrap();
    let todo = parse_todo_input(input).unwrap().todos.unwrap().remove(0);
    assert_eq!(todo.waiting_on, vec!["old"]);
    assert_eq!(todo.waiting_reason.as_deref(), Some("old reason"));
}

#[tokio::test]
async fn removed_item_blockers_are_rejected_with_the_replacement() {
    let _lock = crate::storage::lock_test_env();
    let _home = HomeGuard(jcode_env::var_os("JCODE_HOME"));
    let dir = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", dir.path());
    let tool = TodoTool::new();
    tool.execute(json!({"add":[item(json!({}))]}), context())
        .await
        .unwrap();
    let before = load_todos(SESSION).unwrap();
    for (field, value) in [
        ("completely_blocked", json!({"reason":"No way forward"})),
        (
            "external_blocker",
            json!({"reason":"Waiting", "review_at":"2099-01-01T00:00:00Z"}),
        ),
    ] {
        let error = tool
            .execute(json!({"update":[{"id":"a", field:value}]}), context())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("{field} was removed")), "{error}");
        for replacement in ["waiting_on", "requires_user_auth", "cannot_complete"] {
            assert!(error.contains(replacement), "{error}");
        }
        assert_eq!(load_todos(SESSION).unwrap(), before);
        // Strict-schema providers send every unknown-to-them optional as null.
        tool.execute(json!({"update":[{"id":"a", field:null}]}), context())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn goal_cannot_complete_is_recorded_reported_and_cleared_by_empty_string() {
    let _lock = crate::storage::lock_test_env();
    let _home = HomeGuard(jcode_env::var_os("JCODE_HOME"));
    let dir = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", dir.path());
    let tool = TodoTool::new();
    tool.execute(json!({"add":[item(json!({}))]}), context())
        .await
        .unwrap();
    let group = load_todos(SESSION).unwrap()[0].group.clone();
    let write = |cannot_complete: Value| {
        let mut goal = json!({"closed_feedback_loop":"usable", "delivery_state":"not_started"});
        if let Some(group) = &group {
            goal["group"] = json!(group);
        }
        if !cannot_complete.is_null() {
            goal["cannot_complete"] = cannot_complete;
        }
        json!({"goals":[goal]})
    };
    let output = tool
        .execute(
            write(json!(" Source data was deleted upstream ")),
            context(),
        )
        .await
        .unwrap();
    let goals = load_goals(SESSION).unwrap();
    assert_eq!(
        goals[0].cannot_complete.as_deref(),
        Some("Source data was deleted upstream")
    );
    let todos = load_todos(SESSION).unwrap();
    assert!(crate::todo::todo_goal_cannot_complete(&todos[0], &goals));
    assert_eq!(todos[0].status, "pending", "the todo itself is untouched");
    assert!(
        output.output.contains("Source data was deleted upstream"),
        "{}",
        output.output
    );
    // Omitting the field on a later assessment keeps the declaration.
    tool.execute(write(Value::Null), context()).await.unwrap();
    assert!(load_goals(SESSION).unwrap()[0].cannot_complete.is_some());
    tool.execute(write(json!("")), context()).await.unwrap();
    let goals = load_goals(SESSION).unwrap();
    assert!(goals[0].cannot_complete.is_none());
    assert!(!crate::todo::todo_goal_cannot_complete(&todos[0], &goals));
}

#[tokio::test]
async fn resuming_or_adding_work_in_goal_clears_stale_cannot_complete() {
    let _lock = crate::storage::lock_test_env();
    let _home = HomeGuard(jcode_env::var_os("JCODE_HOME"));
    let dir = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", dir.path());
    let tool = TodoTool::new();
    tool.execute(
        json!({
            "add": [
                {"name": "Prove theorem", "phase": 1, "lane": "resolution", "status": "in_progress", "priority": "high", "confidence": "plausible"},
                {"name": "Publish result", "phase": 2, "lane": "acceptance", "status": "pending", "priority": "high", "confidence": "plausible"}
            ],
            "goals": [
                {"group": "resolution", "closed_feedback_loop": "usable", "delivery_state": "undelivered", "cannot_complete": "No unconditional candidate yet"},
                {"group": "acceptance", "closed_feedback_loop": "usable", "delivery_state": "undelivered", "cannot_complete": "Nothing to publish yet"}
            ]
        }),
        context(),
    )
    .await
    .unwrap();
    let goals = load_goals(SESSION).unwrap();
    assert!(goals.iter().all(|g| g.cannot_complete.is_some()));

    // Updating the active todo in `resolution` without re-declaring `cannot_complete`
    // clears `resolution`'s stale stop while leaving `acceptance` untouched.
    tool.execute(
        json!({
            "update": [
                {"name": "Prove theorem", "status": "in_progress", "description": "Trying new route"}
            ]
        }),
        context(),
    )
    .await
    .unwrap();
    let goals = load_goals(SESSION).unwrap();
    let resolution = goals
        .iter()
        .find(|g| g.group.as_deref() == Some("resolution"))
        .unwrap();
    let acceptance = goals
        .iter()
        .find(|g| g.group.as_deref() == Some("acceptance"))
        .unwrap();
    assert!(resolution.cannot_complete.is_none());
    assert_eq!(
        acceptance.cannot_complete.as_deref(),
        Some("Nothing to publish yet")
    );

    // Adding a new open todo in `acceptance` clears `acceptance`'s stale `cannot_complete`.
    tool.execute(
        json!({
            "add": [
                {"name": "Verify proof gate", "phase": 2, "lane": "acceptance", "status": "pending", "priority": "high", "confidence": "plausible"}
            ]
        }),
        context(),
    )
    .await
    .unwrap();
    let goals = load_goals(SESSION).unwrap();
    let acceptance = goals
        .iter()
        .find(|g| g.group.as_deref() == Some("acceptance"))
        .unwrap();
    assert!(acceptance.cannot_complete.is_none());
}

#[test]
fn pause_schema_is_shared_strict_and_carries_the_guidance() {
    let schema = TodoTool::new().parameters_schema();
    let properties = &schema["properties"];
    // Guidance and pause shapes are written once, on add. Other routes refer
    // to add through intentionally open item schemas.
    let update = &properties["add"]["items"]["properties"];
    for field in ["waiting_on", "requires_user_auth"] {
        let canonical = &update[field];
        let phase_item = &properties["phases"]["items"]["properties"]["lanes"]["items"]["properties"]
            ["items"]["items"];
        assert!(phase_item["properties"].get(field).is_none());
        assert_eq!(phase_item["additionalProperties"], true);
        assert_eq!(canonical["type"], json!(["object", "null"]));
        assert_eq!(canonical["additionalProperties"], false);
        assert!(canonical["description"].is_string());
    }
    assert_eq!(update["waiting_on"]["required"], json!(["ids", "reason"]));
    assert_eq!(update["requires_user_auth"]["required"], json!(["reason"]));
    for removed in [
        "completely_blocked",
        "external_blocker",
        "requires_user_action",
    ] {
        assert!(update.get(removed).is_none(), "{removed}");
    }
    // Pause rules live on the fields, not in the one-sentence tool description.
    let description = TodoTool::new().description().to_string();
    assert!(!description.contains("block"), "{description}");
    assert_eq!(description.matches(['.', ';']).count(), 2, "{description}");
    let auth = update["requires_user_auth"]["description"]
        .as_str()
        .unwrap();
    assert!(auth.starts_with("Pause until the user completes an authentication"));
    assert!(auth.contains("Approvals, decisions, retries"));
    assert!(auth.contains("use waiting_on"));
    let goal = &properties["goals"]["items"]["properties"]["cannot_complete"];
    assert_eq!(goal["type"], "string");
    let goal = goal["description"].as_str().unwrap();
    assert!(goal.contains("genuinely impossible"));
    assert!(goal.contains("Not for failures you can retry or work around"));
    assert!(!schema.to_string().contains("review_at"));
}
