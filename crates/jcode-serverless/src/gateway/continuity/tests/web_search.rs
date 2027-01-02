use super::*;

pub(super) async fn search(history: &mut Vec<Value>, entered: Arc<Notify>, release: Arc<Notify>) {
    use jcode_message_types::provider_native::provider_native_display;
    let item = json!({"type":"web_search_call", "id":"ws_ferry", "status":"completed",
        "action":{"type":"search", "queries":["Pine Cove ferry", "evening times"]},
        "encrypted_content":"private"});
    let display = provider_native_display("openai", &item).unwrap();
    let report = live_event_reporter().unwrap();
    let id = display.id;
    report(LiveTurnEvent::ToolStart {
        id: id.clone(),
        name: display.name,
    });
    entered.notify_one();
    release.notified().await;
    report(LiveTurnEvent::ToolInput {
        id: Some(id.clone()),
        delta: display.input.unwrap().to_string(),
    });
    report(LiveTurnEvent::ToolExec { id: id.clone() });
    report(LiveTurnEvent::ToolDone {
        id,
        output: display.output.unwrap(),
        is_error: false,
    });
    entered.notify_one();
    release.notified().await;
    history.push(json!({"role":"assistant", "content":[
        {"type":"provider_native", "provider":"openai", "item":item}
    ]}));
}

#[tokio::test]
async fn native_web_search_gains_a_label_beside_tokens_and_keeps_it_on_reopen() -> Result<()> {
    let f = Fixture::start().await?;
    let stream = f
        .desktop(FIRST, "search")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    let read = || {
        f.view()
            .header("x-jcode-phone-tool-intents", "1")
            .header("x-jcode-phone-tool-metrics", "1")
    };
    let started = || tokio::time::timeout(Duration::from_secs(3), f.started.notified());
    started().await?;
    let start: Value = read().send().await?.error_for_status()?.json().await?;
    let first = &start["history"]["messages"][1];
    assert_eq!(first["role"], "tool_start");
    assert!(first["tool"]["input"].is_null());
    f.finish.notify_one();
    started().await?;
    let legacy = f.wait_for("active").await?;
    assert!(!legacy.to_string().contains("Pine Cove"));
    let active: Value = read()
        .header(
            "x-jcode-continuity-known",
            start["cursor"].as_str().unwrap(),
        )
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let query = "Pine Cove ferry, evening times";
    let summary = format!("Searched: {query}");
    assert_eq!(
        active["history"]["messages"][1],
        json!({"role":"tool_succeeded", "content":"",
        "tool":{"name":"web_search", "id":"ws_ferry", "input":{"intent":query,"output_bytes":summary.len()}}})
    );
    f.finish.notify_one();
    stream.bytes().await?;
    f.wait_for("ready").await?;
    let saved: Value = read().send().await?.error_for_status()?.json().await?;
    let rows = &saved["history"]["messages"];
    assert_eq!(
        rows[1],
        json!({"role":"tool", "content":summary,
        "tool":{"name":"web_search", "id":"ws_ferry", "input":{"intent":query}}})
    );
    assert_eq!(rows[2]["content"], "done on gateway");
    assert!(!saved.to_string().contains("private"));
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}
