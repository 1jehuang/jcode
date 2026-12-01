//! Purpose: Cover ACP mapping of reasoning, todo plans, Claude Code tool names and file tool content.
//! Invariants: Updates use only ACP schema values T3 decodes; no daemon or provider is contacted.
//! Outbound module/file tree:
//! src/cli/acp/event_mapper_tests.rs
//! ├── src/cli/acp/event_mapper.rs
//! └── external: serde_json [test]
use super::*;

#[test]
fn acp_tool_kind_and_title_cover_claude_code_names() {
    for (name, kind) in [
        ("Bash", "execute"),
        ("Read", "read"),
        ("Edit", "edit"),
        ("MultiEdit", "edit"),
        ("Write", "edit"),
        ("NotebookEdit", "edit"),
        ("Grep", "search"),
        ("Glob", "search"),
        ("LS", "search"),
        ("WebFetch", "fetch"),
        ("WebSearch", "fetch"),
        ("TodoWrite", "think"),
        ("Task", "other"),
        ("ToolSearch", "other"),
        ("mcp__t3-code__send_to_user", "other"),
    ] {
        assert_eq!(tool_kind(name), kind, "{name}");
    }
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard);
    let bash = mapper.map_event(ServerEvent::ToolStart {
        id: "b".to_string(),
        name: "Bash".to_string(),
    });
    assert_eq!(bash[0]["title"], "Running shell command");
    assert!(bash[0].get("_meta").is_none());
    let mcp = mapper.map_event(ServerEvent::ToolStart {
        id: "m".to_string(),
        name: "mcp__t3-code__send_to_user".to_string(),
    });
    assert_eq!(mcp[0]["title"], "t3-code: send_to_user");
    assert_eq!(mcp[0]["_meta"]["toolName"], "mcp__t3-code__send_to_user");
}

#[test]
fn event_mapper_streams_reasoning_as_thought_chunks() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard);
    let mut thought = mapper.map_event(ServerEvent::ReasoningDelta {
        text: "weighing options".to_string(),
    });
    assert!(thought[0]["messageId"].as_str().is_some());
    thought[0].as_object_mut().unwrap().remove("messageId");
    assert_eq!(
        thought,
        vec![json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": "weighing options"},
        })]
    );
    assert!(
        mapper
            .map_event(ServerEvent::ReasoningDelta {
                text: String::new()
            })
            .is_empty()
    );
    assert!(
        mapper
            .map_event(ServerEvent::ReasoningDone {
                duration_secs: Some(1.5)
            })
            .is_empty()
    );
}

#[test]
fn event_mapper_turns_todo_snapshots_into_plans() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard);
    let payload = json!({
        "todos": [
            {"id": "1", "content": "Write tests", "status": "completed", "priority": "high"},
            {"id": "2", "content": "Map events", "status": "in_progress", "priority": "medium"},
            {"id": "3", "content": "Old idea", "status": "cancelled", "priority": "low"},
            {"id": "4", "content": "Ship", "status": "pending", "priority": "urgent"},
        ],
        "plan": {},
        "goals": {},
    });
    let updates = mapper.map_event(ServerEvent::Todos {
        session_id: "session1".to_string(),
        payload: payload.to_string(),
        pushes: true,
    });
    assert_eq!(
        updates,
        vec![json!({
            "sessionUpdate": "plan",
            "entries": [
                {"content": "Write tests", "priority": "high", "status": "completed"},
                {"content": "Map events", "priority": "medium", "status": "in_progress"},
                {"content": "Old idea", "priority": "low", "status": "completed"},
                {"content": "Ship", "priority": "medium", "status": "pending"},
            ],
        })]
    );
    let cleared = mapper.map_event(ServerEvent::Todos {
        session_id: "session1".to_string(),
        payload: json!({"todos": []}).to_string(),
        pushes: true,
    });
    assert_eq!(
        cleared,
        vec![json!({"sessionUpdate": "plan", "entries": []})]
    );
    assert!(
        mapper
            .map_event(ServerEvent::Todos {
                session_id: "session1".to_string(),
                payload: "not json".to_string(),
                pushes: true,
            })
            .is_empty()
    );
}

#[test]
fn event_mapper_turns_claude_code_todowrite_into_a_plan() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard);
    mapper.map_event(ServerEvent::ToolStart {
        id: "todo1".to_string(),
        name: "TodoWrite".to_string(),
    });
    mapper.map_event(ServerEvent::ToolInput {
        id: Some("todo1".to_string()),
        delta: json!({"todos": [
            {"content": "Read code", "status": "completed", "activeForm": "Reading code"},
            {"content": "Fix bug", "status": "in_progress", "activeForm": "Fixing bug"},
        ]})
        .to_string(),
    });
    let updates = mapper.map_event(ServerEvent::ToolExec {
        id: "todo1".to_string(),
        name: "TodoWrite".to_string(),
    });
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0]["kind"], "think");
    assert_eq!(updates[0]["title"], "Updating plan");
    assert_eq!(
        updates[1],
        json!({
            "sessionUpdate": "plan",
            "entries": [
                {"content": "Read code", "priority": "medium", "status": "completed"},
                {"content": "Fix bug", "priority": "medium", "status": "in_progress"},
            ],
        })
    );
}

fn run_tool(mapper: &mut EventMapper, id: &str, name: &str, input: Value) -> Vec<Value> {
    mapper.map_event(ServerEvent::ToolStart {
        id: id.to_string(),
        name: name.to_string(),
    });
    mapper.map_event(ServerEvent::ToolInput {
        id: Some(id.to_string()),
        delta: input.to_string(),
    });
    mapper.map_event(ServerEvent::ToolExec {
        id: id.to_string(),
        name: name.to_string(),
    })
}

#[test]
fn event_mapper_sends_diffs_and_locations_for_file_tools() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard);
    let read = run_tool(
        &mut mapper,
        "r",
        "Read",
        json!({"file_path": "/repo/a.rs", "offset": 40, "limit": 10}),
    );
    assert_eq!(
        read[0]["locations"],
        json!([{"path": "/repo/a.rs", "line": 40}])
    );
    assert!(read[0].get("content").is_none());

    let edit = run_tool(
        &mut mapper,
        "e",
        "Edit",
        json!({"file_path": "/repo/a.rs", "old_string": "foo", "new_string": "bar"}),
    );
    let diff = json!({"type": "diff", "path": "/repo/a.rs", "oldText": "foo", "newText": "bar"});
    assert_eq!(edit[0]["locations"], json!([{"path": "/repo/a.rs"}]));
    assert_eq!(edit[0]["content"], json!([diff]));
    let done = mapper.map_event(ServerEvent::ToolDone {
        id: "e".to_string(),
        name: "Edit".to_string(),
        output: "updated".to_string(),
        error: None,
    });
    assert_eq!(done[0]["status"], "completed");
    assert_eq!(
        done[0]["content"],
        json!([diff, {"type": "content", "content": {"type": "text", "text": "updated"}}])
    );
    assert_eq!(done[0]["locations"], json!([{"path": "/repo/a.rs"}]));

    // jcode's `edit` and Claude Code's MultiEdit share the `edits` array.
    let multi = run_tool(
        &mut mapper,
        "m",
        "edit",
        json!({"file_path": "b.rs", "edits": [
            {"old_string": "a", "new_string": "b"},
            {"old_string": "c", "new_string": "d"},
        ]}),
    );
    assert_eq!(
        multi[0]["content"],
        json!([
            {"type": "diff", "path": "b.rs", "oldText": "a", "newText": "b"},
            {"type": "diff", "path": "b.rs", "oldText": "c", "newText": "d"},
        ])
    );

    let write = run_tool(
        &mut mapper,
        "w",
        "Write",
        json!({"file_path": "/repo/new.txt", "content": "hello\n"}),
    );
    assert_eq!(
        write[0]["content"],
        json!([{"type": "diff", "path": "/repo/new.txt", "newText": "hello\n"}])
    );

    // A failed edit shows its error, not a diff that never landed.
    run_tool(
        &mut mapper,
        "f",
        "Edit",
        json!({"file_path": "/repo/a.rs", "old_string": "x", "new_string": "y"}),
    );
    let failed = mapper.map_event(ServerEvent::ToolDone {
        id: "f".to_string(),
        name: "Edit".to_string(),
        output: "old_string not found".to_string(),
        error: Some("old_string not found".to_string()),
    });
    assert_eq!(failed[0]["status"], "failed");
    assert_eq!(
        failed[0]["content"],
        json!([{"type": "content", "content": {"type": "text", "text": "old_string not found"}}])
    );

    // Execute tools carry the command; non-file tools get no locations.
    let bash = run_tool(&mut mapper, "x", "Bash", json!({"command": "ls -la"}));
    assert_eq!(bash[0]["kind"], "execute");
    assert_eq!(bash[0]["rawInput"]["command"], "ls -la");
    assert!(bash[0].get("locations").is_none());
}

#[test]
fn each_model_response_gets_its_own_message_id() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard);
    let text = |text: &str| ServerEvent::TextDelta { text: text.into() };
    let id = |updates: Vec<Value>| updates[0]["messageId"].as_str().unwrap().to_string();
    let thought = id(mapper.map_event(ServerEvent::ReasoningDelta {
        text: "Checking".into(),
    }));
    let first = id(mapper.map_event(text("Step one")));
    assert_eq!(thought, first, "thought and text of one response share it");
    assert_eq!(id(mapper.map_event(text(" continued"))), first);
    mapper.map_event(ServerEvent::ToolStart {
        id: "t1".into(),
        name: "bash".into(),
    });
    let after_tool = id(mapper.map_event(text("All steps done.")));
    assert_ne!(
        after_tool, first,
        "the reply after a tool call is a new message"
    );

    let boundaries: Vec<ServerEvent> = [
        json!({"type":"done","id":1}),
        json!({"type":"message_end","stop_reason":"end_turn"}),
        json!({"type":"soft_interrupt_injected","content":"also X","point":"D","client_ids":["s1"]}),
        json!({"type":"interrupted"}),
        json!({"type":"error","id":1,"message":"boom"}),
    ]
    .into_iter()
    .map(|event| serde_json::from_value(event).unwrap())
    .collect();
    for boundary in boundaries {
        let before = id(mapper.map_event(text("a")));
        mapper.observe_boundary(&boundary);
        assert_ne!(id(mapper.map_event(text("b"))), before, "{boundary:?}");
    }
}
