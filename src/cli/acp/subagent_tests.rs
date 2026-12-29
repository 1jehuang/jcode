use super::*;

fn member(session_id: &str, parent: Option<&str>, status: &str) -> Value {
    json!({
        "session_id": session_id,
        "friendly_name": format!("{session_id}-name"),
        "status": status,
        "task_label": format!("audit {session_id}"),
        "report_back_to_session_id": parent,
    })
}

fn swarm_status(members: Vec<Value>) -> ServerEvent {
    serde_json::from_value(json!({ "type": "swarm_status", "members": members }))
        .expect("swarm status event")
}

fn subagent_mapper() -> EventMapper {
    EventMapper::new(
        "root".into(),
        AcpProfile::Standard,
        false,
        true,
        false,
        false,
    )
    .with_client_capabilities(AcpClientCapabilities {
        subagents: true,
        ..AcpClientCapabilities::default()
    })
}

#[test]
fn initialize_reads_subagents_client_capability() {
    let caps = |params: Value| AcpClientCapabilities::from_initialize_params(&params);
    assert!(caps(json!({"clientCapabilities": {"subagents": {}}})).subagents);
    assert!(!caps(json!({"clientCapabilities": {"subagents": null}})).subagents);
    assert!(!caps(json!({"clientCapabilities": {"subagents": true}})).subagents);
    assert!(!caps(json!({"clientCapabilities": {}})).subagents);
    assert!(!caps(Value::Null).subagents);
}

#[test]
fn swarm_status_is_withheld_without_the_subagents_capability() {
    let mut mapper = EventMapper::new(
        "root".into(),
        AcpProfile::Standard,
        false,
        false,
        false,
        false,
    );
    let event = swarm_status(vec![member("child", Some("root"), "running")]);
    assert!(mapper.map_event_routed(event).is_empty());
}

#[test]
fn swarm_status_announces_spawned_subtree_then_patches_state() {
    let mut mapper = subagent_mapper();
    let snapshot = |child_status: &str| {
        swarm_status(vec![
            member("root", None, "running"),
            // Listed before its parent: announcement order must still be parent first.
            member("grandchild", Some("child"), "thinking"),
            member("child", Some("root"), child_status),
            member("stranger", Some("someone-else"), "running"),
        ])
    };

    let announced = mapper.map_event_routed(snapshot("running"));
    assert_eq!(
        announced,
        vec![
            RoutedUpdate {
                session_id: None,
                update: json!({
                    "sessionUpdate": "subagent_update",
                    "sessionId": "child",
                    "title": "child-name",
                    "description": "audit child",
                    "state": {"state": "running"},
                }),
            },
            RoutedUpdate {
                session_id: Some("child".into()),
                update: json!({
                    "sessionUpdate": "subagent_update",
                    "sessionId": "grandchild",
                    "title": "grandchild-name",
                    "description": "audit grandchild",
                    "state": {"state": "running"},
                }),
            },
        ]
    );

    // The periodic tick resends identical snapshots; they must stay silent.
    assert!(mapper.map_event_routed(snapshot("running")).is_empty());

    assert_eq!(
        mapper.map_event_routed(snapshot("completed")),
        vec![RoutedUpdate::root(json!({
            "sessionUpdate": "subagent_update",
            "sessionId": "child",
            "state": {"state": "idle", "stopReason": "end_turn"},
        }))]
    );
    let failed = mapper.map_event_routed(snapshot("crashed"));
    assert_eq!(
        failed[0].update["state"],
        json!({"state": "idle", "stopReason": "error"})
    );
    let blocked = mapper.map_event_routed(snapshot("blocked"));
    assert_eq!(
        blocked[0].update["state"],
        json!({"state": "requires_action"})
    );
}

#[test]
fn subagent_roster_survives_across_prompt_mappers() {
    let activity = Arc::new(std::sync::Mutex::new(SessionActivity::default()));
    let mapper = || subagent_mapper().with_activity(activity.clone());
    let event = || swarm_status(vec![member("child", Some("root"), "running")]);
    assert_eq!(mapper().map_event_routed(event()).len(), 1);
    // A later prompt (or the idle drain) must not announce the child again.
    assert!(mapper().map_event_routed(event()).is_empty());
}

#[test]
fn reasoning_and_todos_map_to_thoughts_and_plan() {
    let mut mapper = EventMapper::new(
        "root".into(),
        AcpProfile::Standard,
        false,
        false,
        false,
        false,
    );
    assert_eq!(
        mapper.map_event(ServerEvent::ReasoningDelta {
            text: "weighing options".into()
        }),
        vec![json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": "weighing options"},
        })]
    );

    let payload = json!({
        "todos": [
            {"id": "1", "content": "Read issue", "status": "completed", "priority": "high"},
            {"id": "2", "content": "Fix bug", "status": "in_progress", "priority": "medium"},
            {"id": "3", "content": "Dropped idea", "status": "cancelled", "priority": "low"},
            {"id": "4", "content": "Ship", "status": "pending", "priority": "urgent"},
        ],
        "plan": {},
        "goals": {},
    })
    .to_string();
    assert_eq!(
        mapper.map_event(ServerEvent::Todos {
            session_id: "root".into(),
            payload: payload.clone(),
            pushes: true,
        }),
        vec![json!({
            "sessionUpdate": "plan",
            "entries": [
                {"content": "Read issue", "priority": "high", "status": "completed"},
                {"content": "Fix bug", "priority": "medium", "status": "in_progress"},
                {"content": "Ship", "priority": "medium", "status": "pending"},
            ],
        })]
    );
    // Another session's todos (for example a worker's) are not this plan.
    assert!(
        mapper
            .map_event(ServerEvent::Todos {
                session_id: "worker".into(),
                payload,
                pushes: true,
            })
            .is_empty()
    );
}

/// Between prompts nothing used to read the daemon socket, so pushed events
/// accumulated in the daemon. The idle drain must consume them, then hand the
/// socket back so a later request still receives its own response.
#[cfg(unix)]
#[tokio::test]
async fn idle_session_drains_daemon_events_without_stealing_responses() {
    let (client, server) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let (daemon_reader, mut daemon_writer) = server.into_split();

    // Far more than a socket buffer holds, so the writes only finish if the
    // ACP side keeps reading while idle.
    let detail = "x".repeat(16 * 1024);
    let flood = tokio::spawn(async move {
        for index in 0..256 {
            let event = json!({
                "type": "swarm_status",
                "members": [{
                    "session_id": format!("worker-{index}"),
                    "status": "running",
                    "detail": detail,
                    "report_back_to_session_id": "root",
                }],
            });
            daemon_writer
                .write_all(format!("{event}\n").as_bytes())
                .await
                .unwrap();
        }
        daemon_writer
    });

    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    runtime
        .register_session(DaemonSession::new("root".into(), reader, writer, 2))
        .await;
    let session = runtime.sessions.lock().await.get("root").cloned().unwrap();

    let mut daemon_writer = tokio::time::timeout(std::time::Duration::from_secs(10), flood)
        .await
        .expect("idle ACP session must drain pushed daemon events")
        .unwrap();

    let foreground = session.foreground().await;
    let request_id = session.next_id();
    session
        .send(&Request::Ping { id: request_id })
        .await
        .unwrap();
    let mut daemon_reader = BufReader::new(daemon_reader);
    let mut line = String::new();
    daemon_reader.read_line(&mut line).await.unwrap();
    assert!(line.contains("\"ping\""), "unexpected request: {line}");
    for event in [
        json!({"type": "swarm_status", "members": []}),
        json!({"type": "done", "id": request_id}),
    ] {
        daemon_writer
            .write_all(format!("{event}\n").as_bytes())
            .await
            .unwrap();
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        wait_for_done(&session, request_id),
    )
    .await
    .expect("foreground request must receive its own response")
    .unwrap();
    drop(foreground);
}
