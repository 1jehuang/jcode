use super::*;

fn preview(events: &[LiveTurnEvent], legacy: &str, intents: bool) -> Vec<HistoryMessage> {
    live_rows(
        &LiveTurnProgress {
            events: events.to_vec(),
            text: legacy.into(),
            ..Default::default()
        },
        &Viewer {
            tool_intents: intents,
            ..Default::default()
        },
    )
}

#[test]
fn only_a_complete_explicit_intent_can_leave_the_live_call() {
    use LiveTurnEvent::*;
    let project = |deltas: &[&str]| {
        let mut events = vec![ToolStart {
            id: "a".into(),
            name: "bash".into(),
        }];
        events.extend(deltas.iter().map(|s| ToolInput {
            id: Some("a".into()),
            delta: (*s).into(),
        }));
        preview(&events, "", true)
            .pop()
            .unwrap()
            .tool
            .unwrap()
            .input
    };
    for invalid in [
        r#"{"command":"private","nested":{"intent":"private"}}"#,
        r#"{"intent":"private","intent":"duplicate"}"#,
        r#"{"intent":"unfinished""#,
        r#"{"intent":"one"} {"intent":"two"}"#,
        r#"{"intent":{"intent":"private"}}"#,
        r#"["private"]"#,
        r#"{"intent":" \n\u202e\t"}"#,
    ] {
        assert_eq!(project(&[invalid]), Value::Null);
    }
    assert_eq!(
        project(&[&" ".repeat(MAX_INTENT_INPUT + 1), r#"{"intent":"suffix"}"#]),
        Value::Null
    );
    assert_eq!(
        project(&[
            r#"{"intent":"  Check\n\u202e  \u6d77 sk-testabcdefghijk"#,
            r#"lmno", "command":"private"}"#
        ]),
        json!({"intent":"Check 海 sk-[redacted]"})
    );
    let long = json!({"intent":"🗺".repeat(201)}).to_string();
    assert_eq!(
        project(&[&long]),
        json!({"intent":format!("{}…", "🗺".repeat(200))})
    );
}

#[test]
fn native_web_search_previews_only_the_stated_intent_or_normalized_query() {
    use LiveTurnEvent::*;
    let show = |id: &str, name: &str, input: &str| {
        let events = [
            ToolStart {
                id: id.into(),
                name: name.into(),
            },
            ToolInput {
                id: Some(id.into()),
                delta: input.into(),
            },
            ToolExec { id: id.into() },
        ];
        let rows = preview(&events, "", true);
        assert_eq!(rows[0].role, "tool_running");
        assert!(
            preview(&events, "", false)[0]
                .tool
                .as_ref()
                .unwrap()
                .input
                .is_null()
        );
        rows[0].tool.as_ref().unwrap().input.clone()
    };
    let input = r#"{"query":"  ferry\n times \u202e sk-testabcdefghijklmno", "sources":[{"title":"private"}]}"#;
    assert_eq!(
        show("ws_1", "web_search", input),
        json!({"intent":"ferry times sk-[redacted]"})
    );
    assert_eq!(
        show(
            "srvtoolu_1",
            "web_search",
            r#"{"intent":"Check departures","query":"private"}"#
        ),
        json!({"intent":"Check departures"})
    );
    assert_eq!(
        show(
            "srvtoolu_2",
            "web_search",
            r#"{"intent":"  ","query":"harbor tide"}"#
        ),
        json!({"intent":"harbor tide"})
    );
    assert_eq!(
        show(
            "ws_2",
            "web_search",
            r#"{"query":"https://example.org/ferry?key=private#detail"}"#
        ),
        json!({"intent":"https://example.org/ferry"})
    );
    assert_eq!(show("ws_1", "session_search", input), Value::Null);
    assert_eq!(show("call_1", "web_search", input), Value::Null);
    for invalid in [
        r#"{"query":""}"#,
        r#"{"query":"private""#,
        r#"{"query":"duplicate","query":"private"}"#,
        r#"{"query":"private"}{"query":"other"}"#,
        r#"{"nested":{"query":"private"}}"#,
        r#"{"intent":"one","intent":"two","query":"private"}"#,
        r#"[null,"private"]"#,
    ] {
        assert_eq!(
            show("ws_1", "web_search", invalid),
            Value::Null,
            "{invalid}"
        );
    }
}

#[test]
fn missing_or_reused_call_ids_cannot_inherit_another_intent() {
    use LiveTurnEvent::*;
    let start = || ToolStart {
        id: "a".into(),
        name: "read".into(),
    };
    let input = |id: Option<&str>| ToolInput {
        id: id.map(str::to_owned),
        delta: r#"{"intent":"not for this call"}"#.into(),
    };
    let events = [
        start(),
        input(Some("a")),
        RetryRollback { attempt: 1, max: 2 },
        input(Some("a")),
        start(),
        input(None),
        input(Some("b")),
        ToolExec { id: "a".into() },
        input(Some("a")),
        ToolDone {
            id: "a".into(),
            output: "not for display".into(),
            is_error: false,
        },
    ];
    let rows = preview(&events, "", true);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "tool");
    assert!(rows[0].tool.as_ref().unwrap().input.is_null());
    assert_eq!(rows, preview(&events, "", false));
}

#[test]
fn completed_metrics_are_per_result_and_cannot_come_from_arguments() {
    use LiveTurnEvent::*;
    let output = "Edited f: replaced 1 occurrence(s)\n1- old\n1+ private\n2+ 界";
    let mut progress = LiveTurnProgress::default();
    for id in ["edit", "bad", "empty", "still-running"] {
        progress.events.push(ToolStart {
            id: id.into(),
            name: "edit".into(),
        });
        progress.events.push(ToolInput {
            id: Some(id.into()),
            delta:
                r#"{"intent":"Update docs","output_bytes":800000,"changes":[9,9],"path":"private"}"#
                    .into(),
        });
        progress.events.push(ToolExec { id: id.into() });
    }
    for (id, text, is_error) in [
        ("empty", "", false),
        ("bad", output, true),
        ("edit", output, false),
    ] {
        progress.events.push(ToolDone {
            id: id.into(),
            output: text.into(),
            is_error,
        });
    }
    let rows = live_rows(
        &progress,
        &Viewer {
            tool_intents: true,
            tool_metrics: true,
            ..Default::default()
        },
    );
    let inputs: Vec<_> = rows
        .iter()
        .map(|r| r.tool.as_ref().unwrap().input.clone())
        .collect();
    assert_eq!(
        inputs,
        [
            json!({"intent":"Update docs","output_bytes":output.len(),"changes":[2,1]}),
            json!({"intent":"Update docs","output_bytes":output.len()}),
            json!({"intent":"Update docs","output_bytes":0}),
            json!({"intent":"Update docs"}),
        ]
    );
    assert!(rows.iter().all(|r| r.content.is_empty()));
    assert!(!serde_json::to_string(&rows).unwrap().contains("private"));
}

#[test]
fn retry_keeps_dispatched_rounds_and_drops_only_uncommitted_progress() {
    use LiveTurnEvent::*;
    let start = |id: &str| ToolStart {
        id: id.into(),
        name: "read".into(),
    };
    let events = [
        Text {
            text: "First.".into(),
        },
        start("a"),
        ToolDone {
            id: "a".into(),
            output: "not display text".into(),
            is_error: false,
        },
        ToolExec { id: "a".into() },
        Text {
            text: "partial".into(),
        },
        start("b"),
        RetryRollback { attempt: 1, max: 2 },
        Text {
            text: "Second.".into(),
        },
        ToolExec { id: "b".into() },
        start("b"),
        start("b"),
    ];
    let rows = preview(&events, "stale legacy text", false);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0], assistant("First."));
    assert_eq!(rows[1].role, "tool");
    assert_eq!(rows[2], assistant("Second."));
    assert_eq!(rows[3].role, "tool_running");
    assert_eq!(rows[3].tool.as_ref().unwrap().name, "read");
    assert_eq!(preview(&[], "legacy", true), [assistant("legacy")]);
}
