use super::*;
use serde_json::json;

fn workspaces() -> Vec<Workspace> {
    serde_json::from_value(json!([
        {"id": 72, "idx": 2, "is_active": true, "output": "private-B"},
        {"id": 56, "idx": 1, "is_active": false, "output": "private-A"},
        {"id": 92, "idx": 3, "is_active": true, "output": "private-A"},
    ]))
    .unwrap()
}

fn tiled(pid: u32, column: u64, title: &str) -> Window {
    serde_json::from_value(json!({
        "pid": pid, "workspace_id": 72, "is_focused": false,
        "title": title, "app_id": "private-app", "id": 200,
        "layout": { "pos_in_scrolling_layout": [column, 2] },
    }))
    .unwrap()
}

#[test]
fn last_focus_is_an_event_not_a_scan_or_a_current_focus_flag() {
    let mut windows: Vec<Window> = serde_json::from_value(json!([
        {"pid":10,"workspace_id":72,"is_focused":false,"title":"private",
         "focus_timestamp":{"secs":80,"nanos":123_456_789},"layout":{"pos_in_scrolling_layout":[1,2]}},
        {"pid":20,"workspace_id":56,"is_focused":false,
         "focus_timestamp":{"secs":90,"nanos":123_456_789},"layout":{"pos_in_scrolling_layout":[2,2]}},
        {"pid":30,"workspace_id":72,"is_focused":true,"title":"another app"}
    ])).unwrap();
    let mut times = FocusTimes::default();
    // 5 seconds awake plus an hour of sleep must not move old events.
    for (mono, unix) in [(100, 1_780_000_000), (105, 1_780_003_605)] {
        times.observe(
            &mut windows,
            Duration::from_secs(mono),
            Duration::from_secs(unix),
        );
        let result = placements(
            &windows,
            &workspaces(),
            [("a".into(), vec![10]), ("a".into(), vec![20])].into_iter(),
            |_| None,
        );
        // Preserve geometry of the active copy but use the last actual focus.
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!([
                {"session_id":"a","layout":{"workspace":2,"column":1,"row":2,"focused":false,
                "active":true,"output":2,"focused_at_ms":1_779_999_990_123_u64}}
            ])
        );
        windows.reverse();
    }
    windows[0].focus_timestamp = Some(Timestamp {
        secs: 108,
        nanos: 0,
    });
    times.observe(
        &mut windows,
        Duration::from_secs(110),
        Duration::from_secs(1_780_003_610),
    );
    assert_eq!(windows[0].focused_at_ms.unwrap().get(), 1_780_003_608_000);
}

#[test]
fn no_synthesized_focus_for_unknown_zero_invalid_or_future_events() {
    let mut times = FocusTimes::default();
    let mut window = tiled(10, 1, "");
    window.is_focused = true;
    for event in [
        None,
        Some((0, 0)),
        Some((10, 1_000_000_000)),
        Some((20, 1)),
        Some((u64::MAX, 1)),
    ] {
        window.focus_timestamp = event.map(|(secs, nanos)| Timestamp { secs, nanos });
        times.observe(
            std::slice::from_mut(&mut window),
            Duration::from_secs(20),
            Duration::from_secs(100),
        );
        assert_eq!(window.focused_at_ms, None);
    }
}

#[test]
fn nearest_owner_stable_outputs_and_duplicate_sessions_prefer_focus() {
    let mut focused = tiled(20, 17, "private-title");
    focused.is_focused = true;
    let mut inactive = tiled(22, 7, "another");
    inactive.workspace_id = Some(56);
    let mut windows = vec![
        tiled(10, 24, "unrelated"),
        focused,
        inactive,
        tiled(23, 2, ""),
    ];
    let mut workspaces = workspaces();
    for _ in 0..2 {
        let result = placements(
            &windows,
            &workspaces,
            [
                ("a".into(), vec![55, 20, 10]),
                ("a".into(), vec![50, 23]),
                ("b".into(), vec![51, 22]),
                ("invalid/id".into(), vec![55, 20]),
                ("unrelated".into(), vec![9999]),
            ]
            .into_iter(),
            |_| panic!("unique owners do not need titles"),
        );
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!([
                {"session_id":"a", "layout":{"workspace":2,"column":17,"row":2,"focused":true,"active":true,"output":2}},
                {"session_id":"b", "layout":{"workspace":1,"column":7,"row":2,"focused":false,"active":false,"output":1}},
            ])
        );
        windows.reverse();
        workspaces.reverse();
    }
}

#[test]
fn shared_pid_requires_unique_exact_tui_titles_in_both_directions() {
    let clients = || {
        [
            ("session_fox_1".into(), vec![51, 10]),
            ("session_otter_2".into(), vec![52, 10]),
        ]
        .into_iter()
    };
    let mut windows = vec![
        tiled(10, 9, "🔌 Another [self-dev] · +3 -1 · work ~4s"),
        tiled(
            10,
            1,
            &format!("{} First · working", id::session_icon("fox")),
        ),
        tiled(10, 3, "🔌 Another thing"),
    ];
    let title = |id: &str| {
        Some(
            if id == "session_fox_1" {
                "First"
            } else {
                "Another"
            }
            .to_owned(),
        )
    };
    let matched = placements(&windows, &workspaces(), clients(), title);
    assert_eq!(matched[0].layout.unwrap().column.get(), 1);
    assert_eq!(matched[1].layout.unwrap().column.get(), 9);
    // Two windows with one exact title or two clients with identical title
    // hints must not be assigned by elimination, even when focused.
    windows[2].title = Some("🔌 Another".into());
    windows[2].is_focused = true;
    assert_eq!(
        placements(&windows, &workspaces(), clients(), title)[1].layout,
        None
    );
    let tabs = placements(&windows[..1], &workspaces(), clients(), |_| {
        Some("Another".into())
    });
    assert_eq!(
        serde_json::to_value(tabs).unwrap(),
        json!([
            {"session_id":"session_fox_1"}, {"session_id":"session_otter_2"}
        ])
    );
}

#[test]
fn floating_unknown_and_out_of_range_positions_are_not_guessed() {
    let mut ws = workspaces();
    let outputs = BTreeSet::from(["private-B"]);
    let mut window = tiled(10, 65535, "");
    assert_eq!(
        position(&window, &ws, &outputs).unwrap().column.get(),
        65535
    );
    for column in [0, 65536] {
        assert_eq!(position(&tiled(10, column, ""), &ws, &outputs), None);
    }
    ws[0].idx = 0;
    assert_eq!(position(&window, &ws, &outputs), None);
    ws[0].idx = 1;
    window.layout.as_mut().unwrap().pos_in_scrolling_layout = None;
    assert_eq!(position(&window, &ws, &outputs), None);
    ws[0].output = None;
    assert_eq!(position(&tiled(10, 1, ""), &ws, &outputs), None);
}

#[tokio::test]
async fn niri_socket_is_query_only_and_rejects_incomplete_readings() {
    for ok in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("niri.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (result, ()) = tokio::join!(query(&path), async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let expected = b"\"Windows\"\n\"Workspaces\"\n";
            let mut requests = vec![0; expected.len()];
            socket.read_exact(&mut requests).await.unwrap();
            assert_eq!(&requests, expected);
            socket
                .write_all(b"{\"Ok\":{\"Windows\":[]}}\n")
                .await
                .unwrap();
            if ok {
                socket
                    .write_all(b"{\"Ok\":{\"Workspaces\":[]}}\n")
                    .await
                    .unwrap();
            }
        });
        assert_eq!(result.is_ok(), ok);
    }
}
