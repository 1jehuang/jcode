use super::*;
use anyhow::{Result, anyhow};

#[tokio::test]
async fn multi_wait_metadata_tracks_only_blocking_lifetime() {
    let dir = tempfile::tempdir().unwrap();
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg_multi_wait_metadata";
    let ctx = ctx(sid);
    let task = manager
        .spawn("test", sid, |_| async {
            std::future::pending::<Result<background::TaskResult>>().await
        })
        .await;
    let ids = vec![task.task_id.clone()];
    let result = wait_many(&manager, &ctx, &ids, Duration::ZERO, false, "all")
        .await
        .unwrap();
    assert_eq!(result.0, "timeout");
    assert_eq!(crate::wait_registry::current(sid), None);

    let mut future = Box::pin(wait_many(
        &manager,
        &ctx,
        &ids,
        Duration::from_secs(30),
        false,
        "all",
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                result = &mut future => panic!("unexpected completion: {result:?}"),
                _ = tokio::time::sleep(Duration::from_millis(5)) => {
                    if crate::wait_registry::current(sid).is_some() { break; }
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        crate::wait_registry::current(sid).map(|(reason, _)| reason),
        Some("Waiting for test".into())
    );
    drop(future);
    assert_eq!(crate::wait_registry::current(sid), None);
    manager.cancel(&task.task_id).await.unwrap();
}

#[tokio::test]
async fn delivery_defaults_follow_notify_without_overriding_explicit_wake() {
    let manager = background::global();
    let task = manager
        .spawn("test", "bg-delivery-defaults", |_| std::future::pending())
        .await;
    for (flags, expected) in [
        (json!({}), (true, true)),
        (json!({"notify": false}), (false, false)),
        (json!({"wake": false}), (true, false)),
        (json!({"notify": false, "wake": true}), (true, true)),
    ] {
        let mut input = json!({"action": "delivery", "intent": "Set completion delivery", "task_id": task.task_id});
        input
            .as_object_mut()
            .unwrap()
            .extend(flags.as_object().unwrap().clone());
        let ctx = ToolContext {
            session_id: "bg-delivery-defaults".into(),
            message_id: "message".into(),
            tool_call_id: "delivery-probe".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::Direct,
        };
        BgTool::new().execute(input, ctx).await.unwrap();
        let status = manager.status(&task.task_id).await.unwrap();
        assert_eq!((status.notify, status.wake), expected);
    }
    manager.cancel(&task.task_id).await.unwrap();
}

#[test]
fn status_filter_schema_is_a_typed_enum_and_arrays_still_parse() -> Result<()> {
    let schema = BgTool::new().parameters_schema();
    let filter = &schema["properties"]["status_filter"];
    assert_eq!(filter["type"], json!("string"));
    let advertised = filter["enum"]
        .as_array()
        .ok_or_else(|| anyhow!("status_filter should define an enum"))?;
    for value in advertised {
        assert!(
            !parse_status_filter(Some(value)).is_empty(),
            "advertised status_filter {value} selects nothing"
        );
    }

    // Unadvertised forms stay accepted at runtime.
    let both = parse_status_filter(Some(&json!(["running", "failed"])));
    assert_eq!(both, HashSet::from(["running", "failed"]));
    assert!(parse_status_filter(Some(&json!("all"))).is_empty());
    Ok(())
}

#[test]
fn schema_advertises_only_parameters_the_input_accepts() -> Result<()> {
    let schema = BgTool::new().parameters_schema();
    let properties = schema["properties"]
        .as_object()
        .ok_or_else(|| anyhow!("bg schema should define properties"))?;

    // Every advertised parameter must deserialize into BgInput.
    for (name, property) in properties {
        let sample = match property["type"].as_str() {
            Some("boolean") => json!(true),
            Some("integer") => json!(1),
            Some("array") => json!(["a"]),
            _ => property["enum"][0]
                .as_str()
                .map_or(json!("x"), |value| json!(value)),
        };
        let mut input = json!({"action": "list", "intent": "Check schema"});
        input[name.as_str()] = sample;
        assert!(
            serde_json::from_value::<BgInput>(input).is_ok(),
            "advertised parameter {name} is rejected"
        );
    }

    // Aliases and rarely used knobs are accepted but not paid for per request.
    for hidden in ["lines", "dry_run", "graceful_timeout_ms"] {
        assert!(!properties.contains_key(hidden), "{hidden} is advertised");
    }
    let actions = schema["properties"]["action"]["enum"]
        .as_array()
        .ok_or_else(|| anyhow!("action should define an enum"))?;
    assert!(!actions.contains(&json!("watch")));
    assert!(!actions.contains(&json!("subscribe")));
    let hidden: BgInput = serde_json::from_value(json!({
        "action": "subscribe",
        "intent": "Check hidden aliases",
        "lines": 5,
        "dry_run": true,
        "graceful_timeout_ms": 1000,
        "status_filter": ["running"]
    }))?;
    assert_eq!(resolve_action(&hidden)?, "subscribe");
    assert_eq!(hidden.lines, Some(5));
    assert_eq!(hidden.dry_run, Some(true));
    assert_eq!(hidden.graceful_timeout_ms, Some(1000));
    Ok(())
}

#[test]
fn bg_intent_is_required_and_nonblank() {
    for action in [
        "list",
        "status",
        "output",
        "tail",
        "cancel",
        "cleanup",
        "watch",
        "delivery",
        "subscribe",
        "wait",
    ] {
        assert!(serde_json::from_value::<BgInput>(json!({"action": action})).is_err());
        for intent in [
            Value::Null,
            json!(""),
            json!(" \t\n"),
            json!("\u{2003}"),
            json!(7),
            json!(false),
            json!([]),
            json!({}),
        ] {
            assert!(
                serde_json::from_value::<BgInput>(json!({"action": action, "intent": intent}))
                    .is_err(),
                "accepted invalid intent for {action}"
            );
        }
        let params: BgInput = serde_json::from_value(
            json!({"action": action, "intent": " Inspect background work "}),
        )
        .unwrap();
        assert_eq!(resolve_action(&params).unwrap(), action);
    }
}

#[test]
fn bg_schema_requires_nonblank_intent() {
    for schema in [
        BgTool::new().parameters_schema(),
        BgTool::new().to_definition().input_schema,
    ] {
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("intent"))
        );
        assert_eq!(schema["properties"]["intent"]["type"], "string");
        assert_eq!(schema["properties"]["intent"]["minLength"], 1);
        assert_eq!(schema["properties"]["intent"]["pattern"], "\\S");
    }
}

#[test]
fn resolve_action_infers_wait_from_intent_only_call() -> Result<()> {
    let params: BgInput = serde_json::from_value(json!({
        "intent": "Wait for library tests",
        "latest": true
    }))?;

    assert_eq!(resolve_action(&params)?, "wait");
    Ok(())
}

#[test]
fn resolve_action_reports_clear_error_when_missing_and_not_inferable() -> Result<()> {
    let params: BgInput = serde_json::from_value(json!({
        "intent": "Background task",
    }))?;

    let err = resolve_action(&params).expect_err("action should be required");
    assert!(
        err.to_string().contains("Missing required bg action"),
        "err={err:?}"
    );
    Ok(())
}
