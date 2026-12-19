use super::*;
use crate::tui::TuiState;
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};

fn snapshot() -> Value {
    json!({
        "id": "dashboard_replay_test", "runtime": "serverless",
        "created_at": "2026-12-10T10:00:00Z", "updated_at": "2026-12-10T10:01:00Z",
        "messages": [],
        "replay_events": [{"event":"display_message", "role":"system",
            "timestamp":"2026-12-10T10:00:00Z", "content":"No chat messages recorded"}],
        "replay_facts": {"snapshot":true, "background":false, "client_view": {
            "updated_at_unix_s": 30, "header_seen": true, "truncated": false, "actions": [],
            "frame": {"cols":98, "rows":27, "centered":true,
                "header":"scrolled_off", "surface":"model_picker"}
        }}
    })
}

fn screen(app: &App, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, 16)).unwrap();
    terminal
        .draw(|frame| crate::tui::ui::draw(frame, app))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[tokio::test]
async fn dashboard_polling_tracks_idle_live_completion_and_later_activity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("latest.json");
    let _env = jcode_env::EnvVarGuard::set("JCODE_REPLAY_UPDATE_FILE", &path);
    let mut file = snapshot();
    let session = serde_json::from_value(file.clone()).unwrap();
    let mut events =
        crate::replay::timeline_to_replay_events(&crate::replay::export_timeline(&session));
    let mut app = App::new_for_replay_silent(session);

    // Normal replay must not consume the timeline or inherit dashboard chrome.
    assert!(start(&mut app, &mut events).is_none());
    app.set_replay_facts(ReplayFacts {
        machine: Some("serverless".into()),
        ..Default::default()
    });
    assert!(start(&mut app, &mut events).is_none());
    assert!(!events.is_empty() && app.display_messages().is_empty());
    assert!(app.replay_snapshot().is_none());
    assert!(!screen(&app, 107).contains("Read-only replay"));

    app.centered = false;
    app.set_replay_facts(serde_json::from_value(file["replay_facts"].clone()).unwrap());
    let mut updates = start(&mut app, &mut events).unwrap();
    assert!(events.is_empty() && app.centered && !app.is_processing);
    updates.poll(&mut app); // No replacement yet.
    // Exercise the production frame cache for the one-row placeholder and
    // its one-row replacement. Tests otherwise bypass prepared-frame caches.
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::tui::ui::prepare::set_prep_cache_enabled_for_tests(false);
        }
    }
    let _reset = Reset;
    crate::tui::ui::prepare::set_prep_cache_enabled_for_tests(true);
    let idle = screen(&app, 107);
    assert!(idle.contains("No chat messages recorded"), "{idle}");
    assert!(
        idle.contains("Header: scrolled off · ever seen: yes"),
        "{idle}"
    );
    assert!(
        idle.contains("Client: model picker · 98×27 · centered"),
        "{idle}"
    );

    // As in the dashboard, publish replacements atomically. Use a distinct
    // clock tick for each so this test also works on coarse file systems.
    let mut stamp = SystemTime::UNIX_EPOCH;
    let mut publish = |file: &Value| {
        stamp += Duration::from_secs(2);
        let temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        serde_json::to_writer(temp.as_file(), file).unwrap();
        temp.as_file().set_modified(stamp).unwrap();
        temp.persist(&path).unwrap();
    };
    std::fs::write(&path, b"{").unwrap();
    updates.poll(&mut app);
    let mut other = file.clone();
    other["id"] = json!("other");
    publish(&other);
    updates.poll(&mut app);
    assert!(updates.last_update.is_none());
    assert_eq!(app.session.id, "dashboard_replay_test");

    let command = "Client command · /model · 00:00:20 UTC";
    file["replay_events"][0]["content"] = json!(command);
    publish(&file);
    let version = app.display_messages_version;
    updates.poll(&mut app);
    assert!(app.display_messages_version > version);
    let action = screen(&app, 107);
    assert!(
        action.contains(command) && !action.contains("No chat messages"),
        "{action}"
    );
    assert_eq!(app.display_messages()[0].role, "system");
    let version = app.display_messages_version;
    updates.poll(&mut app);
    assert_eq!(app.display_messages_version, version);

    file["replay_facts"]["client_view"]["frame"]["centered"] = json!(false);
    file["replay_facts"]["live_progress"] = json!({"text":"partial"});
    publish(&file);
    updates.poll(&mut app);
    assert!(!app.centered && app.is_processing);
    assert_eq!(app.streaming_text(), "partial");
    assert!(screen(&app, 80).contains("left-aligned"));

    file["replay_facts"]["live_progress"] = Value::Null;
    file["messages"] = json!([{"id":"msg_00000", "role":"assistant",
        "content":[{"type":"text", "text":"finished"}]}]);
    publish(&file);
    updates.poll(&mut app);
    assert!(!app.is_processing && app.streaming_text().is_empty());
    let finished = screen(&app, 80);
    assert_eq!(finished.matches("finished").count(), 1, "{finished}");

    file["replay_facts"]["client_view"] = Value::Null;
    file["replay_facts"]["background"] = json!(true);
    publish(&file);
    updates.poll(&mut app);
    let background = screen(&app, 64);
    assert!(
        background.contains("Background · reconstructed"),
        "{background}"
    );
    assert!(
        background.contains("Client view unavailable"),
        "{background}"
    );
    assert!(background.contains("Header: unknown"), "{background}");

    file["replay_facts"]["live_progress"] = json!({"text":"later turn"});
    publish(&file);
    updates.poll(&mut app);
    assert!(app.is_processing);
    assert_eq!(app.streaming_text(), "later turn");
}

#[tokio::test]
async fn dashboard_refresh_preserves_scroll_and_an_explicit_matching_override() {
    let mut file = snapshot();
    file["messages"] = json!(
        (0..36)
            .map(|n| json!({
                "id":format!("msg_{n:05}"), "role":"user",
                "content":[{"type":"text", "text":format!("record {n:02}")}]
            }))
            .collect::<Vec<_>>()
    );
    let mut app = App::new_for_replay_silent(serde_json::from_value(file.clone()).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("latest.json");
    std::fs::write(&path, file.to_string()).unwrap();
    assert!(refresh(&mut app, &path));
    assert!(app.centered);
    app.set_centered(true); // CLI override equals the first reported value.
    let bottom = screen(&app, 80);
    assert!(
        bottom.contains("record 35") && bottom.contains("Read-only replay"),
        "{bottom}"
    );
    app.auto_scroll_paused = true;
    app.scroll_offset = 2;
    file["replay_facts"]["client_view"]["frame"]["centered"] = json!(false);
    std::fs::write(&path, file.to_string()).unwrap();
    assert!(refresh(&mut app, &path));
    assert!(app.centered && app.auto_scroll_paused);
    assert_eq!(app.scroll_offset, 2);
    let top = screen(&app, 80);
    assert!(
        !top.contains("record 35") && top.contains("Read-only replay"),
        "{top}"
    );
    assert!(
        top.contains("Client: model picker · 98×27 · left-aligned"),
        "{top}"
    );
}
